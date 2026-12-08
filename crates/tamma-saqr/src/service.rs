//! The Saqr host service: pairing intents, the approval queue, the device registry, live Noise
//! sessions, offline envelope ingest, revocation, routes and recovery — over `saqr.sqlite`.
//!
//! Hosts call [`Saqr::call`] with JSON (the daemon exposes these as `device.*`, `remote.*`,
//! `backup.*` and `saqr.*` RPC methods). Every mutation writes its events into the outbox in
//! the same transaction; [`Saqr::flush`] drains them in order through the [`EventSink`], with
//! each row's key (a UUIDv7) reused downstream as the idempotency key.
//!
//! Lock order is always `conn` → `mem`. The [`CommandExecutor`] runs under the `conn` lock (so a
//! concurrent revocation is linearized before or after the command, never during) and must not
//! call back into this service.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zeroize::Zeroizing;

use crate::allowlist;
use crate::backup::{self, KdfParams, RegistryDevice, RegistrySnapshot};
use crate::client::htu;
use crate::dpop::{ath_for, jwk_thumbprint, verify_proof, ReplayCache, VerifyOptions};
use crate::envelope::{FrameHeader, FrameType};
use crate::error::{codes, ErrorKind, Result, SaqrError};
use crate::keys::HostIdentity;
use crate::noise::{prologue, Responder, Transport};
use crate::qr::{PairingQr, RouteHint, PAIRING_TTL_MS};
use crate::record::{encode_records, seal_frame, split_records, Reassembler};
use crate::routes::{plan_resume, RouteKind, RouteManager};
use crate::sas::{derive_sas, sas_matches, SasTranscript};
use crate::sealed::{self, Purpose};
use crate::store::{self, meta_bump, meta_u64, RootKey};
use crate::util::{
    b64url, b64url_array, b64url_decode, bad_params, bool_param, bytes_param, fingerprint,
    is_handle, opt_str_param, random_bytes, random_id, sha256, str_param,
};

/// Milliseconds since the Unix epoch.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// One event leaving the Saqr runtime (content-free: opaque ids, public fingerprints, states).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SaqrEvent {
    /// Stable idempotency key (a UUIDv7, reused downstream as the command id).
    pub key: String,
    pub event_type: String,
    pub payload: Value,
    pub tags: Vec<(String, String)>,
}

/// Receives committed events in order; an `Err` stops the drain (retried on the next flush).
pub type EventSink = Arc<dyn Fn(&SaqrEvent) -> std::result::Result<(), String> + Send + Sync>;

/// A sink that drops everything.
pub fn null_sink() -> EventSink {
    Arc::new(|_| Ok(()))
}

/// Every event type this crate emits. `DEVICE.*` payloads carry `device_id` and an explicit
/// `status`, so they fold into the store's `paired_devices` projection.
pub const EVENT_TYPES: &[&str] = &[
    "DEVICE.PAIRING.REQUESTED",
    "DEVICE.PAIRING.APPROVED",
    "DEVICE.PAIRING.REJECTED",
    "DEVICE.PAIRING.EXPIRED",
    "DEVICE.SESSION.STARTED",
    "DEVICE.ACCESS.REVOKED",
    "DEVICE.ACCESS.RESTORED",
    "REMOTE.IDENTITY.CREATED",
    "REMOTE.IDENTITY.RESTORED",
    "REMOTE.INVITATION.CREATED",
    "REMOTE.ROUTE.SELECTED",
    "REMOTE.BACKUP.EXPORTED",
];

/// Where a remote command arrived from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    /// A live, authenticated Noise session.
    Live,
    /// An offline envelope held by the relay (or retried directly).
    Held,
}

/// An authorized remote command handed to the host.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteCommand {
    pub device_id: String,
    /// Verified device display label from the local Saqr device registry.
    pub device_label: String,
    pub command_id: String,
    pub method: String,
    pub params: Value,
    pub origin: Origin,
    pub generation: u64,
}

/// The host's execution seam: commits the same canonical command and receipt as local IPC.
pub trait CommandExecutor: Send + Sync {
    fn execute(&self, command: &RemoteCommand) -> Result<Value>;

    /// `(store_id, head_seq)` for `after_seq` resume planning.
    fn cursor(&self) -> Option<(String, u64)> {
        None
    }
}

/// Saqr runtime settings.
#[derive(Clone)]
pub struct SaqrConfig {
    /// State directory (`saqr.sqlite`).
    pub dir: PathBuf,
    /// Where the root key lives (the OS keychain). `None`: [`Saqr::open`] refuses, since the
    /// key is never kept in a file.
    pub root_key: Option<Arc<dyn crate::root_key::RootKeyStore>>,
    /// Route hints advertised in pairing QRs and managed by the route selector.
    pub routes: Vec<RouteHint>,
    pub pairing_ttl_ms: u64,
    pub max_attempts_per_invitation: u32,
    /// Global provisional-handshake budget per minute (op 2).
    pub pairing_attempts_per_minute: usize,
    /// Global session-open attempt budget per minute (op 3).
    pub session_attempts_per_minute: usize,
    /// Global offline/peer envelope ingest attempt budget per minute (op 6).
    pub envelope_attempts_per_minute: usize,
    pub dpop_max_age_ms: u64,
    pub dpop_future_skew_ms: u64,
    pub reassembly_timeout_ms: u64,
    /// Default recovery KDF parameters.
    pub backup_params: KdfParams,
    pub clock: Clock,
}

impl std::fmt::Debug for SaqrConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaqrConfig")
            .field("dir", &self.dir)
            .field("routes", &self.routes)
            .field("pairing_ttl_ms", &self.pairing_ttl_ms)
            .finish_non_exhaustive()
    }
}

impl SaqrConfig {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        SaqrConfig {
            dir: dir.into(),
            root_key: None,
            routes: Vec::new(),
            pairing_ttl_ms: PAIRING_TTL_MS,
            max_attempts_per_invitation: 5,
            pairing_attempts_per_minute: 30,
            session_attempts_per_minute: 120,
            envelope_attempts_per_minute: 240,
            dpop_max_age_ms: 60_000,
            dpop_future_skew_ms: 5_000,
            reassembly_timeout_ms: crate::record::DEFAULT_REASSEMBLY_TIMEOUT_MS,
            backup_params: KdfParams::DEFAULT,
            clock: Arc::new(crate::util::now_ms),
        }
    }
}

struct Session {
    device_id: String,
    generation: u64,
    jkt: String,
    transport: Transport,
    reassembler: Reassembler,
    binding_nonce: String,
    ath: String,
}

struct Memory {
    replay: ReplayCache,
    sessions: HashMap<String, Session>,
    routes: RouteManager,
    attempts: VecDeque<u64>,
    session_attempts: VecDeque<u64>,
    envelope_attempts: VecDeque<u64>,
}

/// Derives a stable, non-secret account subject digest from a signed-in user identity (e.g.
/// account user id or email). Never stores raw credentials or seat values.
pub fn account_subject(identity: &str) -> String {
    let normalized = identity.trim().to_ascii_lowercase();
    let mut input = Vec::with_capacity(32 + normalized.len());
    input.extend_from_slice(b"tamma-saqr/account-subject/v1\0");
    input.extend_from_slice(normalized.as_bytes());
    b64url(&sha256(&input))
}

/// A paired peer device that passed active admission, desktop-kind, and same-user ownership checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPeerDevice {
    pub device_id: String,
    pub label: String,
    pub device_kind: String,
    pub remote_host_id: Option<String>,
    pub peer_route: Option<String>,
    pub generation: u64,
    pub envelope_epoch: u64,
    /// True when the peer currently holds an active live Noise session.
    pub online: bool,
}

/// Parameters for registering a remote desktop computer after this computer completes
/// SAS-verified pairing and receives a Noise IK session grant from that computer.
#[derive(Clone, Copy)]
pub struct OutboundDesktopPeer<'a> {
    pub device_id: &'a str,
    pub label: &'a str,
    pub platform: &'a str,
    pub jkt: &'a str,
    pub signing_public: &'a str,
    pub noise_public: &'a str,
    pub remote_host_id: &'a str,
    pub peer_route: &'a str,
    pub generation: u64,
    pub envelope_epoch: u64,
    pub envelope_secret: &'a [u8; 32],
    /// The remote computer's relay mailbox handle (RFC 7638 thumbprint of its verified signing
    /// key), used to reach it through the relay as this paired device.
    pub relay_handle: Option<&'a str>,
    /// This computer's DPoP signing seed for the paired device identity; stored wrapped so the
    /// relay can authenticate this computer as that device.
    pub relay_signing_seed: Option<&'a [u8; 32]>,
}

impl std::fmt::Debug for OutboundDesktopPeer<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboundDesktopPeer")
            .field("device_id", &self.device_id)
            .field("label", &self.label)
            .field("platform", &self.platform)
            .field("jkt", &self.jkt)
            .field("remote_host_id", &self.remote_host_id)
            .field("peer_route", &self.peer_route)
            .field("generation", &self.generation)
            .field("envelope_epoch", &self.envelope_epoch)
            .field("envelope_secret", &"<redacted>")
            .field("relay_handle", &self.relay_handle)
            .field(
                "relay_signing_seed",
                &self.relay_signing_seed.map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// What a sender needs to reach a paired desktop peer through the relay as its paired device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerRelayTarget {
    /// The remote computer's relay mailbox handle.
    pub handle: String,
    /// This computer's device id in the remote computer's registry.
    pub device_id: String,
}

/// Reads this computer's own device id (see [`Saqr::set_local_device`]).
pub type LocalDevice = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The Saqr host runtime.
pub struct Saqr {
    cfg: SaqrConfig,
    conn: Mutex<Connection>,
    root: RootKey,
    identity: RwLock<HostIdentity>,
    mem: Mutex<Memory>,
    sink: EventSink,
    executor: RwLock<Option<Arc<dyn CommandExecutor>>>,
    owner_subject: RwLock<Option<String>>,
    /// The person's own name for this computer, shown to paired devices; `None` until set.
    host_label: RwLock<Option<String>>,
    /// This computer's own device id (`dev-…`), read live; never a paired device's id.
    local_device: RwLock<Option<LocalDevice>>,
    /// Commands executing right now, by `(device_id, command_id)`. A duplicate that arrives
    /// meanwhile waits for the first to finish instead of running twice.
    in_flight: Mutex<HashMap<(String, String), Arc<InFlight>>>,
    /// Told when sessions are dropped by the host (revoke, route switch, restore), so the
    /// transport can close their sockets at once.
    sessions_closed: RwLock<Option<SessionsClosedHook>>,
}

/// Sessions the host dropped, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionsClosed {
    /// The refusal code to show the remote: `DEVICE.REVOKED`, `DEVICE.REPAIR_REQUIRED` or
    /// `SESSION.UNKNOWN` (a route switch; reconnect).
    pub reason: &'static str,
    /// `(session_id, device_id)` of every dropped session.
    pub sessions: Vec<(String, String)>,
    /// Set for a revoke: the device whose relay access must end now.
    pub revoked_device: Option<String>,
}

/// Called after the sessions are dropped, with no Saqr lock held, so it may call back into
/// [`Saqr`] (see `the_closed_sessions_hook_may_call_back_into_saqr`).
pub type SessionsClosedHook = Arc<dyn Fn(&SessionsClosed) + Send + Sync>;

/// One executing command. Set to done (and waiters woken) when its claim is dropped.
#[derive(Default)]
struct InFlight {
    done: Mutex<bool>,
    finished: Condvar,
}

impl InFlight {
    fn wait(&self) {
        let Ok(mut done) = self.done.lock() else {
            return;
        };
        while !*done {
            done = match self.finished.wait(done) {
                Ok(d) => d,
                Err(_) => return,
            };
        }
    }
}

/// Whether two request digests are equal, compared in constant time.
fn same_digest(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Reads whose results are never stored: running one again is harmless, so they take no
/// reservation and leave no receipt.
fn unrecorded_read(method: &str) -> bool {
    matches!(
        method,
        "events.resume"
            | "quota.read"
            | "remote.ping"
            | "thread.list"
            | "thread.read"
            | "workflow.list"
            | "workflow.read"
            | "inbox.list"
            | "diff.read"
    )
}

/// Turns reservations into their "interrupted" receipts: all of them (`None`, at open) or one
/// `(device_id, command_id)` whose command is no longer running. Returns how many it settled.
fn settle_reservations(conn: &Connection, only: Option<(&str, &str)>) -> Result<usize> {
    let (device, command) = only.unzip();
    if only.is_some() {
        let any: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM reservations WHERE device_id = ?1 AND command_id = ?2)",
            params![device, command],
            |r| r.get(0),
        )?;
        if !any {
            return Ok(0);
        }
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT OR IGNORE INTO receipts (device_id, command_id, generation, receipt, created_at, request_digest)
         SELECT device_id, command_id, generation, receipt, created_at, request_digest FROM reservations
         WHERE ?1 IS NULL OR (device_id = ?1 AND command_id = ?2)",
        params![device, command],
    )?;
    let settled = tx.execute(
        "DELETE FROM reservations WHERE ?1 IS NULL OR (device_id = ?1 AND command_id = ?2)",
        params![device, command],
    )?;
    tx.commit()?;
    Ok(settled)
}

/// SHA-256 (base64url) of a command's method and canonical params: object keys sorted at every
/// level, no whitespace. Stored with each receipt so a reused command id can be told apart
/// from a retry of the same command.
fn request_digest(method: &str, params: &Value) -> String {
    fn canonical(v: &Value, out: &mut String) {
        match v {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String(k.clone()).to_string());
                    out.push(':');
                    canonical(&map[k], out);
                }
                out.push('}');
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    canonical(item, out);
                }
                out.push(']');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut text = String::with_capacity(64);
    text.push_str(method);
    text.push('\n');
    canonical(params, &mut text);
    b64url(&sha256(text.as_bytes()))
}

/// A claim on a `(device_id, command_id)`. Dropping it, on success, error or panic, removes the
/// entry and wakes any duplicate waiting on it.
struct InFlightClaim<'a> {
    saqr: &'a Saqr,
    key: (String, String),
    flight: Arc<InFlight>,
    /// Whether the command leaves a receipt, and so holds a durable reservation.
    recorded: bool,
}

impl InFlightClaim<'_> {
    /// Drops the reservation of a command that ended with an error, so the same id may be
    /// sent again. Best effort: a reservation left behind only turns a retry into
    /// `COMMAND.INTERRUPTED`, never into a second run.
    fn release_reservation(&self) {
        if !self.recorded {
            return;
        }
        if let Ok(conn) = self.saqr.db() {
            let _ = conn.execute(
                "DELETE FROM reservations WHERE device_id = ?1 AND command_id = ?2",
                params![self.key.0, self.key.1],
            );
        }
    }
}

impl Drop for InFlightClaim<'_> {
    fn drop(&mut self) {
        if let Ok(mut table) = self.saqr.in_flight.lock() {
            table.remove(&self.key);
        }
        if let Ok(mut done) = self.flight.done.lock() {
            *done = true;
        }
        self.flight.finished.notify_all();
    }
}

impl std::fmt::Debug for Saqr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saqr")
            .field("dir", &self.cfg.dir)
            .finish_non_exhaustive()
    }
}

/// Every JSON method [`Saqr::call`] serves.
pub const METHODS: &[&str] = &[
    "saqr.status",
    "saqr.host.bundle",
    "device.pair.start",
    "device.pair.pending",
    "device.pair.approve",
    "device.pair.reject",
    "device.list",
    "device.revoke",
    "device.peer.configure",
    "remote.status",
    "remote.route.select",
    "remote.pair.handshake",
    "remote.session.open",
    "remote.frame",
    "remote.envelope.ingest",
    "remote.wake.hint",
    "backup.export",
    "backup.restore",
];

fn poisoned() -> SaqrError {
    SaqrError::internal("saqr state lock poisoned")
}

fn ctx_identity(host_id: &str, epoch: u64) -> String {
    format!("host-identity\0{host_id}\0{epoch}")
}

fn ctx_envelope(device_id: &str, epoch: u64) -> String {
    format!("envelope-secret\0{device_id}\0{epoch}")
}

fn ctx_peer_relay(device_id: &str) -> String {
    format!("peer-relay-key\0{device_id}")
}

fn i64_of(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn u64_of(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// Writes an outbox event inside the caller's transaction.
fn emit(
    conn: &Connection,
    event_type: &'static str,
    payload: Value,
    device_id: Option<&str>,
) -> Result<()> {
    debug_assert!(EVENT_TYPES.contains(&event_type), "{event_type}");
    let tags = match device_id {
        Some(d) => Value::Array(vec![Value::Array(vec![
            Value::String("deviceId".to_owned()),
            Value::String(d.to_owned()),
        ])]),
        None => Value::Array(Vec::new()),
    };
    conn.execute(
        "INSERT INTO outbox (event_key, event_type, payload, tags) VALUES (?1, ?2, ?3, ?4)",
        params![
            uuid::Uuid::now_v7().to_string(),
            event_type,
            payload.to_string(),
            tags.to_string()
        ],
    )?;
    Ok(())
}

#[derive(Debug, Clone)]
struct DeviceRow {
    device_id: String,
    label: String,
    platform: String,
    jkt: String,
    signing_public: String,
    noise_public: String,
    generation: u64,
    status: String,
    approved_at: u64,
    revoked_at: Option<u64>,
    last_seen_at: Option<u64>,
    envelope_epoch: u64,
    push_enabled: bool,
    repair_required: bool,
    device_kind: String,
    remote_host_id: Option<String>,
    account_subject: Option<String>,
    peer_route: Option<String>,
}

const DEVICE_COLUMNS: &str = "device_id, label, platform, jkt, signing_public, noise_public, generation, status, approved_at, revoked_at, last_seen_at, envelope_epoch, push_enabled, repair_required, device_kind, remote_host_id, account_subject, peer_route";

fn device_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DeviceRow> {
    Ok(DeviceRow {
        device_id: r.get(0)?,
        label: r.get(1)?,
        platform: r.get(2)?,
        jkt: r.get(3)?,
        signing_public: r.get(4)?,
        noise_public: r.get(5)?,
        generation: u64_of(r.get(6)?),
        status: r.get(7)?,
        approved_at: u64_of(r.get(8)?),
        revoked_at: r.get::<_, Option<i64>>(9)?.map(u64_of),
        last_seen_at: r.get::<_, Option<i64>>(10)?.map(u64_of),
        envelope_epoch: u64_of(r.get(11)?),
        push_enabled: r.get::<_, i64>(12)? != 0,
        repair_required: r.get::<_, i64>(13)? != 0,
        device_kind: r.get(14)?,
        remote_host_id: r.get(15)?,
        account_subject: r.get(16)?,
        peer_route: r.get(17)?,
    })
}

fn load_device(conn: &Connection, device_id: &str) -> Result<Option<DeviceRow>> {
    Ok(conn
        .query_row(
            &format!("SELECT {DEVICE_COLUMNS} FROM devices WHERE device_id = ?1"),
            [device_id],
            device_from_row,
        )
        .optional()?)
}

fn device_json(d: &DeviceRow, sessions: usize) -> Value {
    let mut out = json!({
        "deviceId": d.device_id,
        "label": d.label,
        "platform": d.platform,
        "deviceKind": d.device_kind,
        "jkt": d.jkt,
        "noiseFingerprint": b64url_decode(&d.noise_public).map(|k| fingerprint(&k)).unwrap_or_default(),
        "generation": d.generation,
        "status": d.status,
        "approvedAt": d.approved_at,
        "revokedAt": d.revoked_at,
        "lastSeenAt": d.last_seen_at,
        "envelopeEpoch": d.envelope_epoch,
        "pushEnabled": d.push_enabled,
        "repairRequired": d.repair_required,
        "activeSessions": sessions,
    });
    if let Some(host_id) = &d.remote_host_id {
        out["remoteHostId"] = json!(host_id);
    }
    if let Some(route) = &d.peer_route {
        out["peerRoute"] = json!(route);
    }
    out
}

/// Content-free label sanitation (labels are shown on the desktop).
fn clean_label(raw: &str) -> Result<String> {
    let label: String = raw.chars().filter(|c| !c.is_control()).take(64).collect();
    if label.trim().is_empty() {
        return Err(bad_params("`label` must not be empty"));
    }
    Ok(label)
}

fn clean_platform(raw: &str) -> Result<String> {
    if raw.is_empty()
        || raw.len() > 16
        || !raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    {
        return Err(bad_params("`platform` must be a short lowercase token"));
    }
    Ok(raw.to_owned())
}

impl Saqr {
    /// Opens (or initializes) `cfg.dir`, loading or generating the host identity.
    pub fn open(cfg: SaqrConfig, sink: EventSink) -> Result<Saqr> {
        std::fs::create_dir_all(&cfg.dir)?;
        restrict_dir(&cfg.dir);
        let keys = cfg
            .root_key
            .clone()
            .ok_or_else(|| SaqrError::internal("no keychain for the Saqr root key"))?;
        // The key first: an open refused for want of it writes nothing, not even the database.
        let root = RootKey::load(&cfg.dir, keys.as_ref())?;
        let conn = store::open(&cfg.dir.join(store::DB_FILE))?;
        // Nothing runs yet in this process: every reservation is from one that stopped mid-run.
        settle_reservations(&conn, None)?;
        let now = (cfg.clock)();
        let identity = match conn
            .query_row(
                "SELECT host_id, identity_epoch, wrapped_secrets FROM host_identity WHERE id = 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .optional()?
        {
            Some((host_id, epoch, wrapped)) => {
                let secrets = root.unwrap(&ctx_identity(&host_id, u64_of(epoch)), &wrapped)?;
                identity_from_secrets(&host_id, &secrets)?
            }
            None => {
                let id = HostIdentity::generate();
                store_identity(&conn, &root, &id, 1, now)?;
                emit(
                    &conn,
                    "REMOTE.IDENTITY.CREATED",
                    json!({"hostId": id.host_id(), "signingFingerprint": id.signing_fingerprint(), "noiseFingerprint": id.noise_fingerprint(), "identityEpoch": 1}),
                    None,
                )?;
                id
            }
        };
        let mut routes = RouteManager::new();
        for r in &cfg.routes {
            routes.configure(r.kind, &r.address);
        }
        let mem = Memory {
            replay: ReplayCache::new(cfg.dpop_max_age_ms + cfg.dpop_future_skew_ms, 1024, 4096),
            sessions: HashMap::new(),
            routes,
            attempts: VecDeque::new(),
            session_attempts: VecDeque::new(),
            envelope_attempts: VecDeque::new(),
        };
        let saqr = Saqr {
            cfg,
            conn: Mutex::new(conn),
            root,
            identity: RwLock::new(identity),
            mem: Mutex::new(mem),
            sink,
            executor: RwLock::new(None),
            owner_subject: RwLock::new(None),
            host_label: RwLock::new(None),
            local_device: RwLock::new(None),
            in_flight: Mutex::new(HashMap::new()),
            sessions_closed: RwLock::new(None),
        };
        saqr.expire_pending()?;
        let _ = saqr.flush();
        Ok(saqr)
    }

    /// Sets the signed-in user's non-secret account subject digest for same-user peer verification.
    /// Reads this computer's own device id. A device asking to pair under that id is refused,
    /// so a remote's actions can never pass for this computer's own.
    pub fn set_local_device(&self, read: LocalDevice) {
        if let Ok(mut slot) = self.local_device.write() {
            *slot = Some(read);
        }
    }

    fn is_local_device(&self, device_id: &str) -> bool {
        let read = self.local_device.read().ok().and_then(|r| r.clone());
        read.and_then(|read| read())
            .is_some_and(|own| own == device_id)
    }

    pub fn set_owner_subject(&self, subject: Option<String>) {
        if let Ok(mut slot) = self.owner_subject.write() {
            *slot = subject.filter(|s| !s.trim().is_empty());
        }
    }

    /// Sets the person's own name for this computer (`None`: the generic default). Paired
    /// devices see it as `hostName`; the OS computer name is never sent.
    pub fn set_host_label(&self, label: Option<String>) {
        if let Ok(mut slot) = self.host_label.write() {
            *slot = label;
        }
    }

    /// The name paired devices see for this computer: the configured label or
    /// [`crate::util::DEFAULT_HOST_LABEL`].
    pub fn host_label(&self) -> String {
        let configured = self.host_label.read().ok().and_then(|l| l.clone());
        crate::util::host_label(configured.as_deref())
    }

    /// The currently set signed-in account subject digest, if any.
    pub fn owner_subject(&self) -> Option<String> {
        self.owner_subject.read().ok().and_then(|s| s.clone())
    }

    /// Registers a remote desktop peer on the initiating computer after SAS-confirmed pairing
    /// and a Noise IK session grant returned `(generation, envelope_epoch, envelope_secret)`.
    ///
    /// Trust comes from the signed-in host account (`owner_subject`), the 4-character SAS code
    /// confirmed on both screens, and Desktop-session gating in `tammad`.
    pub fn register_outbound_desktop_peer(&self, peer: &OutboundDesktopPeer<'_>) -> Result<Value> {
        let Some(local_owner) = self.owner_subject() else {
            return Err(SaqrError::unauthenticated(
                codes::SIGN_IN_REQUIRED,
                "sign in before pairing another computer",
            ));
        };
        if !is_handle(peer.device_id, 8, 128) || !is_handle(peer.remote_host_id, 4, 128) {
            return Err(bad_params("desktop peer identifiers are malformed"));
        }
        let label = clean_label(peer.label)?;
        let platform = clean_platform(peer.platform)?;
        let route = validate_peer_route(peer.peer_route)?;
        let now = self.now();
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        tx.execute(
            &format!(
                "INSERT INTO devices ({DEVICE_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8, NULL, ?8, ?9, 1, 0, 'desktop', ?10, ?11, ?12)
                 ON CONFLICT (device_id) DO UPDATE SET label = excluded.label, platform = excluded.platform, jkt = excluded.jkt,
                   signing_public = excluded.signing_public, noise_public = excluded.noise_public, generation = excluded.generation,
                   status = 'active', approved_at = excluded.approved_at, revoked_at = NULL, last_seen_at = excluded.last_seen_at,
                   envelope_epoch = excluded.envelope_epoch, push_enabled = 1, repair_required = 0, device_kind = 'desktop',
                   remote_host_id = excluded.remote_host_id, account_subject = excluded.account_subject,
                   peer_route = excluded.peer_route"
            ),
            params![
                peer.device_id,
                label,
                platform,
                peer.jkt,
                peer.signing_public,
                peer.noise_public,
                i64_of(peer.generation),
                i64_of(now),
                i64_of(peer.envelope_epoch),
                peer.remote_host_id,
                local_owner,
                route,
            ],
        )?;
        tx.execute(
            "UPDATE envelope_keys SET retire_after = ?2 WHERE device_id = ?1 AND epoch != ?3 AND retire_after IS NULL",
            params![
                peer.device_id,
                i64_of(now + sealed::MAX_ENVELOPE_TTL_MS),
                i64_of(peer.envelope_epoch)
            ],
        )?;
        let wrapped = self.root.wrap(
            &ctx_envelope(peer.device_id, peer.envelope_epoch),
            peer.envelope_secret.as_slice(),
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO envelope_keys (device_id, epoch, wrapped_secret, created_at, retire_after) VALUES (?1, ?2, ?3, ?4, NULL)",
            params![
                peer.device_id,
                i64_of(peer.envelope_epoch),
                wrapped,
                i64_of(now)
            ],
        )?;
        let relay_handle = peer
            .relay_handle
            .filter(|h| is_handle(h, 16, 128))
            .map(str::to_owned);
        let relay_key = match (relay_handle.as_ref(), peer.relay_signing_seed) {
            (Some(_), Some(seed)) => Some(
                self.root
                    .wrap(&ctx_peer_relay(peer.device_id), seed.as_slice())?,
            ),
            _ => None,
        };
        tx.execute(
            "UPDATE devices SET peer_relay_handle = ?2, peer_relay_key = ?3 WHERE device_id = ?1",
            params![
                peer.device_id,
                relay_key.as_ref().and(relay_handle.as_deref()),
                relay_key
            ],
        )?;
        let noise_fp = b64url_decode(peer.noise_public)
            .map(|k| fingerprint(&k))
            .unwrap_or_default();
        emit(
            &tx,
            "DEVICE.PAIRING.APPROVED",
            json!({
                "device_id": peer.device_id,
                "status": "active",
                "label": label,
                "platform": platform,
                "deviceKind": "desktop",
                "jkt": peer.jkt,
                "noiseFingerprint": noise_fp,
                "generation": peer.generation,
                "approvedAt": now,
            }),
            Some(peer.device_id),
        )?;
        tx.commit()?;
        drop(conn);
        let _ = self.flush();
        Ok(json!({
            "deviceId": peer.device_id,
            "label": label,
            "platform": platform,
            "deviceKind": "desktop",
            "remoteHostId": peer.remote_host_id,
            "peerRoute": route,
            "generation": peer.generation,
            "envelopeEpoch": peer.envelope_epoch,
            "status": "active",
        }))
    }

    /// The relay mailbox of a paired same-user desktop peer, when this computer saved the keys
    /// to reach it through the relay at pairing time. `None` for peers paired before relay
    /// delivery existed (they need pairing again to use the relay).
    pub fn peer_relay_target(
        &self,
        device_id: &str,
        expected_owner_subject: Option<&str>,
    ) -> Result<Option<PeerRelayTarget>> {
        let peer = self.verify_same_user_peer(device_id, expected_owner_subject)?;
        let conn = self.db()?;
        let row: Option<(Option<String>, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT peer_relay_handle, peer_relay_key FROM devices WHERE device_id = ?1",
                [device_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(match row {
            Some((Some(handle), Some(_))) => Some(PeerRelayTarget {
                handle,
                device_id: peer.device_id,
            }),
            _ => None,
        })
    }

    /// A one-time DPoP proof for `htu` signed with this computer's paired device key for
    /// `device_id`, so the remote computer's relay mailbox admits this computer as that device.
    pub fn peer_relay_auth(&self, device_id: &str, htu: &str) -> Result<String> {
        let wrapped: Option<Vec<u8>> = {
            let conn = self.db()?;
            conn.query_row(
                "SELECT peer_relay_key FROM devices WHERE device_id = ?1 AND status = 'active' AND repair_required = 0 AND device_kind = 'desktop'",
                [device_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten()
        };
        let wrapped = wrapped.ok_or_else(|| {
            SaqrError::forbidden(
                codes::DEVICE_REPAIR_REQUIRED,
                "pair this computer again to send messages through the relay",
            )
        })?;
        let plain = self.root.unwrap(&ctx_peer_relay(device_id), &wrapped)?;
        let seed: [u8; 32] = plain
            .as_slice()
            .try_into()
            .map_err(|_| SaqrError::internal("peer relay key has the wrong length"))?;
        let seed = Zeroizing::new(seed);
        let key = ed25519_dalek::SigningKey::from_bytes(&seed);
        Ok(crate::dpop::build_proof(
            &key,
            &crate::dpop::ProofClaims {
                htm: "GET",
                htu,
                now_ms: self.now(),
                jti: &random_id::<16>(),
                nonce: None,
                ath: None,
            },
        ))
    }

    /// Configures a direct WebSocket route (`ws://` or `wss://`) for reaching a paired desktop peer.
    pub fn set_peer_route(&self, device_id: &str, route: Option<&str>) -> Result<()> {
        let cleaned = match route {
            Some(r) => Some(validate_peer_route(r)?),
            None => None,
        };
        let conn = self.db()?;
        let device = load_device(&conn, device_id)?
            .ok_or_else(|| SaqrError::not_found(codes::DEVICE_UNKNOWN, "no such device"))?;
        check_desktop_peer(&device)?;
        write_peer_route(&conn, device_id, cleaned.as_deref())
    }

    /// Stores a shared per-device envelope secret (wrapped under the root key) for a paired desktop
    /// peer, allowing this computer to seal `Purpose::DesktopPeer` envelopes and open receipts
    /// from that peer.
    pub fn store_peer_envelope_secret(
        &self,
        device_id: &str,
        epoch: u64,
        secret: &[u8; 32],
    ) -> Result<()> {
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        let device = load_device(&tx, device_id)?
            .ok_or_else(|| SaqrError::not_found(codes::DEVICE_UNKNOWN, "no such device"))?;
        check_admission(&device)?;
        check_desktop_peer(&device)?;
        self.write_peer_envelope_secret(&tx, device_id, epoch, secret)?;
        tx.commit()?;
        Ok(())
    }

    fn write_peer_envelope_secret(
        &self,
        tx: &Transaction<'_>,
        device_id: &str,
        epoch: u64,
        secret: &[u8; 32],
    ) -> Result<()> {
        let now = self.now();
        let stored_epoch =
            i64::try_from(epoch).map_err(|_| bad_params("`envelopeEpoch` is too large"))?;
        tx.execute(
            "UPDATE envelope_keys SET retire_after = ?2 WHERE device_id = ?1 AND epoch != ?3 AND retire_after IS NULL",
            params![device_id, i64_of(now + sealed::MAX_ENVELOPE_TTL_MS), stored_epoch],
        )?;
        let wrapped = self
            .root
            .wrap(&ctx_envelope(device_id, epoch), secret.as_slice())?;
        tx.execute(
            "INSERT OR REPLACE INTO envelope_keys (device_id, epoch, wrapped_secret, created_at, retire_after) VALUES (?1, ?2, ?3, ?4, NULL)",
            params![device_id, stored_epoch, wrapped, i64_of(now)],
        )?;
        tx.execute(
            "UPDATE devices SET envelope_epoch = ?2 WHERE device_id = ?1",
            params![device_id, stored_epoch],
        )?;
        Ok(())
    }

    /// Verifies that `device_id` is an active paired desktop peer owned by `expected_owner_subject`
    /// (the signed-in user). Never permits phones or another person's device.
    pub fn verify_same_user_peer(
        &self,
        device_id: &str,
        expected_owner_subject: Option<&str>,
    ) -> Result<VerifiedPeerDevice> {
        let device = {
            let conn = self.db()?;
            load_same_user_peer(&conn, device_id, expected_owner_subject)?
        };
        let online = self
            .mem()?
            .sessions
            .values()
            .any(|s| s.device_id == device_id);
        Ok(VerifiedPeerDevice {
            device_id: device.device_id,
            label: device.label,
            device_kind: device.device_kind,
            remote_host_id: device.remote_host_id,
            peer_route: device.peer_route,
            generation: device.generation,
            envelope_epoch: device.envelope_epoch,
            online,
        })
    }

    /// Verifies same-user desktop peer ownership and seals a `peer.*` command into a
    /// `Purpose::DesktopPeer` offline/relay frame bound to the paired device's epoch and generation.
    pub fn seal_peer_frame(
        &self,
        device_id: &str,
        expected_owner_subject: Option<&str>,
        command_id: &str,
        method: &str,
        params: Value,
        expires_at_ms: u64,
    ) -> Result<(VerifiedPeerDevice, Vec<u8>)> {
        if !method.starts_with("peer.") {
            return Err(SaqrError::forbidden(
                codes::METHOD_FORBIDDEN,
                "only peer.* methods may use desktop peer envelopes",
            ));
        }
        allowlist::check_offline(method)?;
        let peer = self.verify_same_user_peer(device_id, expected_owner_subject)?;
        let Some(host_id) = peer.remote_host_id.clone() else {
            return Err(SaqrError::forbidden(
                codes::PEER_OWNER_MISMATCH,
                "paired desktop peer is missing its remote host identity",
            ));
        };
        let now = self.now();
        let secret = {
            let conn = self.db()?;
            self.envelope_secret(&conn, device_id, peer.envelope_epoch, now)?
        };
        let header = FrameHeader {
            v: 1,
            host_id: host_id.clone(),
            device_id: device_id.to_owned(),
            frame_type: FrameType::Command,
            holdable: true,
            command_id: Some(command_id.to_owned()),
            dedupe_key: Some(command_id.to_owned()),
        };
        let body = json!({
            "hostId": host_id,
            "deviceId": device_id,
            "commandId": command_id,
            "expectedGeneration": peer.generation,
            "expiresAt": expires_at_ms,
            "method": method,
            "params": params,
        });
        let epoch = u32::try_from(peer.envelope_epoch).unwrap_or(u32::MAX);
        let frame = sealed::seal(
            &secret,
            &header,
            Purpose::DesktopPeer,
            epoch,
            expires_at_ms,
            &serde_json::to_vec(&body).unwrap_or_default(),
        )?;
        Ok((peer, frame))
    }

    /// Authenticates and opens a `Purpose::DesktopPeer` receipt returned by a remote desktop peer
    /// for `expected_command_id`. Never accepts forged, expired, or mismatched receipts.
    pub fn open_peer_receipt(
        &self,
        device_id: &str,
        expected_owner_subject: Option<&str>,
        expected_command_id: &str,
        frame: &[u8],
    ) -> Result<Value> {
        let peer = self.verify_same_user_peer(device_id, expected_owner_subject)?;
        let Some(expected_host_id) = peer.remote_host_id.as_deref() else {
            return Err(SaqrError::forbidden(
                codes::PEER_OWNER_MISMATCH,
                "paired desktop peer is missing its remote host identity",
            ));
        };
        let parsed = sealed::parse(frame)?;
        if parsed.purpose != Purpose::DesktopPeer
            || parsed.header.frame_type != FrameType::Response
            || parsed.header.device_id != device_id
            || parsed.header.host_id != expected_host_id
            || parsed.header.command_id.as_deref() != Some(expected_command_id)
        {
            return Err(SaqrError::invalid(
                codes::ENVELOPE_PURPOSE,
                "not a valid desktop peer receipt for this command",
            ));
        }
        let now = self.now();
        let secret = {
            let conn = self.db()?;
            self.envelope_secret(&conn, device_id, u64::from(parsed.epoch), now)?
        };
        let plain = parsed.open(&secret, now)?;
        let receipt: Value = serde_json::from_slice(&plain).map_err(|_| {
            SaqrError::invalid(codes::ENVELOPE_MALFORMED, "peer receipt body is not JSON")
        })?;
        if receipt.get("commandId").and_then(Value::as_str) != Some(expected_command_id)
            || receipt.get("status").and_then(Value::as_str) != Some("committed")
        {
            return Err(SaqrError::invalid(
                codes::ENVELOPE_ROUTING,
                "peer receipt does not confirm the sent command",
            ));
        }
        Ok(receipt)
    }

    /// Installs the host's command executor.
    pub fn set_executor(&self, executor: Arc<dyn CommandExecutor>) {
        if let Ok(mut slot) = self.executor.write() {
            *slot = Some(executor);
        }
    }

    pub fn handles(method: &str) -> bool {
        METHODS.contains(&method)
    }

    fn now(&self) -> u64 {
        (self.cfg.clock)()
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| poisoned())
    }

    fn mem(&self) -> Result<MutexGuard<'_, Memory>> {
        self.mem.lock().map_err(|_| poisoned())
    }

    fn with_identity<T>(&self, f: impl FnOnce(&HostIdentity) -> T) -> Result<T> {
        let id = self.identity.read().map_err(|_| poisoned())?;
        Ok(f(&id))
    }

    pub fn host_id(&self) -> Result<String> {
        self.with_identity(|i| i.host_id().to_owned())
    }

    pub fn gateway_route(&self, kind: RouteKind, address: Option<&str>) -> Result<()> {
        let mut mem = self.mem()?;
        if let Some(url) = address {
            mem.routes.configure(kind, url);
            mem.routes.report(kind, true, None, self.now())?;
        } else {
            mem.routes.remove(kind);
        }
        // No healthy candidate is expected when disabling the last transport.
        let _ = mem.routes.select();
        Ok(())
    }

    /// Installs the hook told about sessions the host drops (see [`SessionsClosed`]).
    pub fn on_sessions_closed(&self, hook: SessionsClosedHook) {
        if let Ok(mut slot) = self.sessions_closed.write() {
            *slot = Some(hook);
        }
    }

    /// Whether a session is still open.
    pub fn has_session(&self, id: &str) -> bool {
        self.mem().is_ok_and(|m| m.sessions.contains_key(id))
    }

    fn notify_closed(&self, closed: SessionsClosed) {
        if closed.sessions.is_empty() && closed.revoked_device.is_none() {
            return;
        }
        let hook = self.sessions_closed.read().ok().and_then(|h| h.clone());
        if let Some(hook) = hook {
            hook(&closed);
        }
    }

    pub fn close_session(&self, id: &str) {
        if let Ok(mut mem) = self.mem() {
            mem.sessions.remove(id);
        }
    }

    pub fn relay_handle(&self) -> Result<String> {
        self.with_identity(|i| jwk_thumbprint(&i.signing_public()))
    }

    pub fn relay_auth(&self, htu: &str) -> Result<String> {
        self.with_identity(|i| {
            crate::dpop::build_proof(
                i.signing_key(),
                &crate::dpop::ProofClaims {
                    htm: "GET",
                    htu,
                    now_ms: self.now(),
                    jti: &random_id::<16>(),
                    nonce: None,
                    ath: None,
                },
            )
        })
    }

    pub fn relay_state(&self) -> Result<(Value, Vec<Value>)> {
        let conn = self.db()?;
        let generation = meta_u64(&conn, "allowlist_generation")?;
        let allowlist = allowlist_sync(&conn, generation)?;
        let now = self.now();
        let mut open = conn.prepare(
            "SELECT token_hash, expires_at FROM invitations
             WHERE consumed_at IS NULL AND expires_at > ?1 ORDER BY expires_at DESC LIMIT 32",
        )?;
        let mut intents = open
            .query_map([i64_of(now)], |row| {
                let handle: String = row.get(0)?;
                let expiry: u64 = row.get(1)?;
                Ok(json!({"t":"pairing.open","pairingHandle":handle,"expiresAt":expiry}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut approved = conn.prepare(
            "SELECT i.token_hash,r.device_id,r.jkt FROM invitations i
             JOIN pairing_requests r USING(invitation_id)
             JOIN devices d ON d.device_id=r.device_id AND d.jkt=r.jkt
             WHERE i.expires_at>?1 AND r.status='approved' AND d.status='active' LIMIT 32",
        )?;
        let rows = approved.query_map([i64_of(now)], |row| {
            let handle: String = row.get(0)?;
            let device: String = row.get(1)?;
            let jkt: String = row.get(2)?;
            Ok(json!({"t":"pairing.approve","pairingHandle":handle,"deviceId":device,"jkt":jkt}))
        })?;
        for row in rows {
            intents.push(row?);
        }
        Ok((allowlist, intents))
    }

    /// Dispatches one JSON call, then drains the outbox.
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        let p = &params;
        let out = match method {
            "saqr.status" | "remote.status" => self.status(),
            "saqr.host.bundle" => self.with_identity(|i| json!(i.bundle())),
            "device.pair.start" => self.pair_start(p),
            "device.pair.pending" => self.pair_pending(),
            "device.pair.approve" => self.pair_approve(p),
            "device.pair.reject" => self.pair_reject(p),
            "device.list" => self.device_list(),
            "device.revoke" => self.revoke(str_param(p, "deviceId")?),
            "device.peer.configure" => self.peer_configure(p),
            "remote.route.select" => self.route_select(p),
            "remote.pair.handshake" => self.pair_handshake(&bytes_param(p, "message")?),
            "remote.session.open" => self.session_open(&bytes_param(p, "message")?),
            "remote.frame" => self.frame(str_param(p, "sessionId")?, &bytes_param(p, "records")?),
            "remote.envelope.ingest" => self.envelope_ingest(&bytes_param(p, "frame")?),
            "remote.wake.hint" => self.wake_hint(str_param(p, "deviceId")?),
            "backup.export" => self.backup_export(p),
            "backup.restore" => self.backup_restore(p),
            _ => Err(SaqrError::not_found(
                codes::UNKNOWN_METHOD,
                "unknown saqr method",
            )),
        };
        if let Err(e) = self.flush() {
            tracing::warn!(code = e.code, "saqr outbox flush deferred");
        }
        out
    }

    /// Drains undelivered outbox events in commit order. Returns how many were delivered.
    pub fn flush(&self) -> Result<usize> {
        let conn = self.db()?;
        let rows: Vec<(i64, SaqrEvent)> = {
            let mut stmt = conn.prepare(
                "SELECT seq, event_key, event_type, payload, tags FROM outbox WHERE delivered = 0 ORDER BY seq LIMIT 512",
            )?;
            let mapped = stmt.query_map([], |r| {
                let payload: String = r.get(3)?;
                let tags: String = r.get(4)?;
                Ok((
                    r.get::<_, i64>(0)?,
                    SaqrEvent {
                        key: r.get(1)?,
                        event_type: r.get(2)?,
                        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
                        tags: serde_json::from_str(&tags).unwrap_or_default(),
                    },
                ))
            })?;
            mapped.collect::<rusqlite::Result<_>>()?
        };
        let mut delivered = 0;
        for (seq, ev) in rows {
            if let Err(e) = (self.sink)(&ev) {
                tracing::warn!(error = %e, event_type = %ev.event_type, "saqr event delivery deferred");
                break;
            }
            conn.execute("UPDATE outbox SET delivered = 1 WHERE seq = ?1", [seq])?;
            delivered += 1;
        }
        Ok(delivered)
    }

    // ------------------------------------------------------------------------------------
    // Status and routes
    // ------------------------------------------------------------------------------------

    fn status(&self) -> Result<Value> {
        let conn = self.db()?;
        let count = |status: &str| -> Result<i64> {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM devices WHERE status = ?1",
                [status],
                |r| r.get(0),
            )?)
        };
        let (active, revoked, repair) = (
            count("active")?,
            count("revoked")?,
            count("repair_required")?,
        );
        let now = self.now();
        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pairing_requests WHERE status = 'pending' AND expires_at > ?1",
            [i64_of(now)],
            |r| r.get(0),
        )?;
        let identity_epoch: i64 = conn.query_row(
            "SELECT identity_epoch FROM host_identity WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        let allowlist_generation = meta_u64(&conn, "allowlist_generation")?;
        let routing_epoch = meta_u64(&conn, "routing_epoch")?;
        drop(conn);
        let mem = self.mem()?;
        let (host_id, sfp, nfp, bundle) = self.with_identity(|i| {
            (
                i.host_id().to_owned(),
                i.signing_fingerprint(),
                i.noise_fingerprint(),
                i.bundle(),
            )
        })?;
        Ok(json!({
            "protocol": crate::PROTOCOL_VERSION,
            "hostId": host_id,
            "signingFingerprint": sfp,
            "noiseFingerprint": nfp,
            "bundle": bundle,
            "identityEpoch": identity_epoch,
            "routingEpoch": routing_epoch,
            "allowlistGeneration": allowlist_generation,
            "routes": mem.routes.routes(),
            "activeRoute": mem.routes.active(),
            "routeGeneration": mem.routes.generation(),
            "sessions": mem.sessions.len(),
            "devices": {"active": active, "revoked": revoked, "repairRequired": repair, "pending": pending},
            "remotePty": false,
        }))
    }

    fn route_select(&self, p: &Value) -> Result<Value> {
        let now = self.now();
        let conn = self.db()?;
        let mut mem = self.mem()?;
        let mut staged = mem.routes.clone();
        for c in p
            .get("configure")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let kind = RouteKind::parse(str_param(c, "kind")?)?;
            let address = str_param(c, "address")?;
            if address.is_empty() || address.len() > 256 {
                return Err(bad_params("`address` must be 1..256 characters"));
            }
            staged.configure(kind, address);
        }
        for r in p
            .get("reports")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let kind = RouteKind::parse(str_param(r, "kind")?)?;
            let latency = r
                .get("latencyMs")
                .and_then(Value::as_u64)
                .and_then(|l| u32::try_from(l).ok());
            staged.report(kind, bool_param(r, "healthy"), latency, now)?;
        }
        match p.get("pin") {
            Some(Value::String(k)) => staged.pin(Some(RouteKind::parse(k)?))?,
            Some(Value::Null) => staged.pin(None)?,
            _ => {}
        }
        // A route change means new physical connections: fresh handshakes, fresh keys. The
        // dropped sessions are announced, so their sockets close now.
        let drop_sessions = |mem: &mut Memory| {
            let sessions: Vec<_> = mem
                .sessions
                .drain()
                .map(|(id, s)| (id, s.device_id))
                .collect();
            SessionsClosed {
                reason: codes::SESSION_UNKNOWN,
                sessions,
                revoked_device: None,
            }
        };
        let before = staged.generation();
        let selection = match staged.select() {
            Ok(selection) => selection,
            Err(err) => {
                // Input validation passed and the route table legitimately transitioned to no
                // healthy route (e.g. reporting the sole active route unhealthy). Commit the
                // updated route state, fence the lost active route's generation, and close
                // sessions bound to the dead transport.
                let generation_changed = staged.generation() != before;
                mem.routes = staged;
                let closed = generation_changed.then(|| drop_sessions(&mut mem));
                drop(mem);
                drop(conn);
                if let Some(closed) = closed {
                    self.notify_closed(closed);
                }
                return Err(err);
            }
        };
        let generation_changed = staged.generation() != before;
        let sessions_closed = if generation_changed {
            mem.sessions.len()
        } else {
            0
        };
        if generation_changed {
            emit(
                &conn,
                "REMOTE.ROUTE.SELECTED",
                json!({"kind": selection.kind, "generation": selection.generation, "from": selection.switched_from}),
                None,
            )?;
        }
        mem.routes = staged;
        let closed = generation_changed.then(|| drop_sessions(&mut mem));
        let out = json!({
            "selected": selection,
            "routes": mem.routes.routes(),
            "sessionsClosed": sessions_closed,
        });
        drop(mem);
        drop(conn);
        if let Some(closed) = closed {
            self.notify_closed(closed);
        }
        Ok(out)
    }

    // ------------------------------------------------------------------------------------
    // Pairing (D7-1)
    // ------------------------------------------------------------------------------------

    fn pair_start(&self, p: &Value) -> Result<Value> {
        let now = self.now();
        let ttl = p
            .get("ttlMs")
            .and_then(Value::as_u64)
            .map_or(self.cfg.pairing_ttl_ms, |t| {
                t.clamp(10_000, self.cfg.pairing_ttl_ms)
            });
        let token = random_id::<24>();
        let invitation_id = random_id::<12>();
        let expires_at = now + ttl;
        let conn = self.db()?;
        conn.execute(
            "INSERT INTO invitations (invitation_id, token_hash, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params![invitation_id, b64url(&sha256(token.as_bytes())), i64_of(now), i64_of(expires_at)],
        )?;
        emit(
            &conn,
            "REMOTE.INVITATION.CREATED",
            json!({"invitationId": invitation_id, "expiresAt": expires_at}),
            None,
        )?;
        let routes: Vec<RouteHint> = self
            .mem()?
            .routes
            .routes()
            .iter()
            .map(|r| RouteHint {
                kind: r.kind,
                address: r.address.clone(),
            })
            .collect();
        let (qr, bundle) = self.with_identity(|i| {
            (
                PairingQr {
                    host_id: i.host_id().to_owned(),
                    host_signing_fingerprint: i.signing_fingerprint(),
                    host_noise_fingerprint: i.noise_fingerprint(),
                    invitation: token.clone(),
                    expires_at_ms: expires_at,
                    routes,
                },
                i.bundle(),
            )
        })?;
        Ok(json!({
            "invitationId": invitation_id,
            "uri": qr.encode(),
            "routes": qr.routes.iter().map(|r| json!({"kind":r.kind,"address":r.address})).collect::<Vec<_>>(),
            "expiresAt": expires_at,
            "ttlMs": ttl,
            "hostId": qr.host_id,
            "signingFingerprint": qr.host_signing_fingerprint,
            "noiseFingerprint": qr.host_noise_fingerprint,
            "bundle": bundle,
        }))
    }

    fn record_attempt(
        bucket: &mut VecDeque<u64>,
        now: u64,
        limit: usize,
        code: &'static str,
        message: &'static str,
    ) -> Result<()> {
        while bucket
            .front()
            .is_some_and(|t| now.saturating_sub(*t) > 60_000)
        {
            bucket.pop_front();
        }
        if bucket.len() >= limit {
            return Err(SaqrError::new(ErrorKind::RateLimited, code, message));
        }
        bucket.push_back(now);
        Ok(())
    }

    fn rate_limit_pairing(&self, now: u64) -> Result<()> {
        let mut mem = self.mem()?;
        Self::record_attempt(
            &mut mem.attempts,
            now,
            self.cfg.pairing_attempts_per_minute,
            codes::PAIRING_RATE_LIMITED,
            "too many pairing attempts; wait a minute",
        )
    }

    fn rate_limit_session_open(&self, now: u64) -> Result<()> {
        let mut mem = self.mem()?;
        Self::record_attempt(
            &mut mem.session_attempts,
            now,
            self.cfg.session_attempts_per_minute,
            codes::RATE_LIMITED,
            "too many session attempts; wait a minute",
        )
    }

    fn rate_limit_envelope_ingest(&self, now: u64) -> Result<()> {
        let mut mem = self.mem()?;
        Self::record_attempt(
            &mut mem.envelope_attempts,
            now,
            self.cfg.envelope_attempts_per_minute,
            codes::RATE_LIMITED,
            "too many envelope ingest attempts; wait a minute",
        )
    }

    /// Provisional pairing: Noise IK message 1 carrying the pairing request.
    fn pair_handshake(&self, message: &[u8]) -> Result<Value> {
        let now = self.now();
        let (host_id, sfp, nfp) = self.with_identity(|i| {
            (
                i.host_id().to_owned(),
                i.signing_fingerprint(),
                i.noise_fingerprint(),
            )
        })?;
        let mut responder =
            self.with_identity(|i| Responder::new(i.noise_secret(), &prologue(&host_id)))?;
        let (payload, rs) = responder.read_message1(message)?;
        let v: Value = serde_json::from_slice(&payload)
            .map_err(|_| bad_params("pairing request is not JSON"))?;
        if v.get("t").and_then(Value::as_str) != Some("pair.request") {
            return Err(bad_params("expected a pairing request"));
        }
        let invitation = str_param(&v, "invitation")?;
        let device_id = str_param(&v, "deviceId")?;
        let nonce = str_param(&v, "nonce")?;
        let device_nfp = str_param(&v, "noiseFingerprint")?;
        if !is_handle(device_id, 8, 128)
            || !is_handle(nonce, 8, 128)
            || !is_handle(invitation, 22, 128)
        {
            return Err(bad_params("pairing request fields are malformed"));
        }
        if self.is_local_device(device_id) {
            return Err(bad_params(
                "a device can't pair under this computer's own id",
            ));
        }
        let label = clean_label(str_param(&v, "label")?)?;
        let platform = clean_platform(str_param(&v, "platform")?)?;
        let device_kind = match opt_str_param(&v, "deviceKind") {
            Some("desktop") => "desktop",
            Some("phone") | None => "phone",
            Some(_) => return Err(bad_params("`deviceKind` must be `phone` or `desktop`")),
        };
        let remote_host_id = opt_str_param(&v, "remoteHostId")
            .filter(|s| is_handle(s, 4, 128))
            .map(str::to_owned);
        let wire_subject = opt_str_param(&v, "accountSubject")
            .filter(|s| is_handle(s, 8, 128))
            .map(str::to_owned);
        let signing_public: [u8; 32] = v["jwk"]["x"]
            .as_str()
            .filter(|_| v["jwk"]["kty"] == "OKP" && v["jwk"]["crv"] == "Ed25519")
            .and_then(b64url_array)
            .ok_or_else(|| bad_params("`jwk` must be an Ed25519 public JWK"))?;
        let jkt = jwk_thumbprint(&signing_public);

        // Desktop peer trust comes from: (1) signed-in host account identity (`owner_subject`,
        // fail-closed when signed out), (2) mandatory 4-character SAS confirmation on both screens,
        // and (3) Desktop-session host vouching at `device.pair.approve`. A self-asserted wire
        // `accountSubject` is checked only for immediate mismatch rejection and is NEVER persisted.
        if device_kind == "desktop" {
            if remote_host_id.is_none() {
                return Err(bad_params("desktop peer pairing requires `remoteHostId`"));
            }
            let Some(local_owner) = self.owner_subject() else {
                return Err(SaqrError::unauthenticated(
                    codes::SIGN_IN_REQUIRED,
                    "sign in before pairing another computer",
                ));
            };
            if let Some(ref claimed) = wire_subject {
                if claimed != &local_owner {
                    return Err(SaqrError::forbidden(
                        codes::PEER_OWNER_MISMATCH,
                        "cannot pair a computer signed in to a different account",
                    ));
                }
            }
        }
        let persisted_request_subject: Option<String> = None;

        // Invitation: count the attempt first so failures consume the budget.
        let invitation_id = {
            let conn = self.db()?;
            let row = conn
                .query_row(
                    "SELECT invitation_id, expires_at, consumed_at, attempts FROM invitations WHERE token_hash = ?1",
                    [b64url(&sha256(invitation.as_bytes()))],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, i64>(3)?)),
                )
                .optional()?;
            let Some((id, expires_at, consumed_at, attempts)) = row else {
                return Err(SaqrError::not_found(
                    codes::INVITATION_UNKNOWN,
                    "this pairing code is not known to the host",
                ));
            };
            // Only a request naming a real invitation spends the host's pairing budget, so
            // anyone who can reach the gateway without one can't use it up.
            self.rate_limit_pairing(now)?;
            conn.execute(
                "UPDATE invitations SET attempts = attempts + 1 WHERE invitation_id = ?1",
                [&id],
            )?;
            if consumed_at.is_some() {
                return Err(SaqrError::conflict(
                    codes::INVITATION_USED,
                    "this pairing code was already used",
                ));
            }
            if u64_of(expires_at) <= now {
                return Err(SaqrError::expired(
                    codes::INVITATION_EXPIRED,
                    "this pairing code expired",
                ));
            }
            if u64_of(attempts) >= u64::from(self.cfg.max_attempts_per_invitation) {
                return Err(SaqrError::new(
                    ErrorKind::RateLimited,
                    codes::PAIRING_RATE_LIMITED,
                    "too many attempts for this pairing code",
                ));
            }
            if load_device(&conn, device_id)?.is_some_and(|d| d.status == "active") {
                return Err(SaqrError::conflict(
                    codes::ALREADY_PAIRED,
                    "this device is already paired",
                ));
            }
            (id, u64_of(expires_at))
        };

        // The Noise static in the handshake must be the key the device claims.
        if fingerprint(&rs) != device_nfp {
            return Err(SaqrError::unauthenticated(
                codes::PAIRING_KEY_MISMATCH,
                "the device Noise key does not match its claim",
            ));
        }
        let transcript = SasTranscript {
            host_signing_fingerprint: &sfp,
            host_noise_fingerprint: &nfp,
            device_jkt: &jkt,
            device_noise_fingerprint: device_nfp,
            invitation,
            nonce,
        };
        let ath = ath_for(transcript.canonical().as_bytes());
        let pair_htu = htu(&host_id, "pair");
        let proof = verify_proof(
            str_param(&v, "dpop")?,
            &VerifyOptions {
                method: "POST",
                url: &pair_htu,
                now_ms: now,
                max_age_ms: self.cfg.dpop_max_age_ms,
                max_future_skew_ms: self.cfg.dpop_future_skew_ms,
                expected_jkt: Some(&jkt),
                expected_nonce: None,
                expected_ath: Some(&ath),
            },
        )?;
        self.mem()?
            .replay
            .check_and_record(&proof.jkt, &proof.jti, now)?;
        let sas = derive_sas(&transcript);
        let request_id = random_id::<12>();
        let (invitation_id, expires_at) = invitation_id;
        {
            let conn = self.db()?;
            conn.execute(
                "INSERT INTO pairing_requests (request_id, invitation_id, device_id, label, platform, jkt, signing_public, noise_public, sas, status, created_at, expires_at, device_kind, remote_host_id, account_subject)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', ?10, ?11, ?12, ?13, ?14)",
                params![request_id, invitation_id, device_id, label, platform, jkt, b64url(&signing_public), b64url(&rs), sas, i64_of(now), i64_of(expires_at), device_kind, remote_host_id, persisted_request_subject],
            )?;
            emit(
                &conn,
                "DEVICE.PAIRING.REQUESTED",
                json!({"device_id": device_id, "status": "pending", "requestId": request_id, "label": label, "platform": platform, "jktPrefix": &jkt[..8], "requestedAt": now}),
                Some(device_id),
            )?;
        }
        let reply = json!({"t": "pair.pending", "requestId": request_id, "expiresAt": expires_at});
        let (m2, _provisional) =
            responder.write_message2(&serde_json::to_vec(&reply).unwrap_or_default())?;
        Ok(json!({
            "requestId": request_id,
            "deviceId": device_id,
            "label": label,
            "sas": sas,
            "expiresAt": expires_at,
            "message": b64url(&m2),
        }))
    }

    fn expire_pending(&self) -> Result<usize> {
        let now = self.now();
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        let expired: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT request_id, device_id FROM pairing_requests WHERE status = 'pending' AND expires_at <= ?1")?;
            let rows = stmt.query_map([i64_of(now)], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (request_id, device_id) in &expired {
            tx.execute("UPDATE pairing_requests SET status = 'expired', decided_at = ?2 WHERE request_id = ?1", params![request_id, i64_of(now)])?;
            if load_device(&tx, device_id)?.is_none() {
                emit(
                    &tx,
                    "DEVICE.PAIRING.EXPIRED",
                    json!({"device_id": device_id, "status": "expired", "requestId": request_id}),
                    Some(device_id),
                )?;
            }
        }
        tx.commit()?;
        Ok(expired.len())
    }

    fn pair_pending(&self) -> Result<Value> {
        self.expire_pending()?;
        let conn = self.db()?;
        let mut stmt = conn.prepare(
            "SELECT request_id, device_id, label, platform, jkt, sas, expires_at, created_at, device_kind FROM pairing_requests WHERE status = 'pending' ORDER BY created_at",
        )?;
        let rows = stmt.query_map([], |r| {
            let jkt: String = r.get(4)?;
            Ok(json!({
                "requestId": r.get::<_, String>(0)?,
                "deviceId": r.get::<_, String>(1)?,
                "label": r.get::<_, String>(2)?,
                "platform": r.get::<_, String>(3)?,
                "deviceKind": r.get::<_, String>(8)?,
                "jktPrefix": jkt.chars().take(8).collect::<String>(),
                "sas": r.get::<_, String>(5)?,
                "expiresAt": r.get::<_, i64>(6)?,
                "requestedAt": r.get::<_, i64>(7)?,
            }))
        })?;
        let items: Vec<Value> = rows.collect::<rusqlite::Result<_>>()?;
        Ok(json!({"pending": items}))
    }

    fn pair_approve(&self, p: &Value) -> Result<Value> {
        let request_id = str_param(p, "requestId")?;
        let typed = opt_str_param(p, "sas");
        let now = self.now();
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        let row = tx
            .query_row(
                "SELECT invitation_id, device_id, label, platform, jkt, signing_public, noise_public, sas, status, expires_at, device_kind, remote_host_id, account_subject FROM pairing_requests WHERE request_id = ?1",
                [request_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, i64>(9)?,
                        r.get::<_, String>(10)?,
                        r.get::<_, Option<String>>(11)?,
                        r.get::<_, Option<String>>(12)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            invitation_id,
            device_id,
            label,
            platform,
            jkt,
            signing_public,
            noise_public,
            sas,
            status,
            expires_at,
            device_kind,
            remote_host_id,
            peer_subject,
        )) = row
        else {
            return Err(SaqrError::not_found(
                codes::REQUEST_UNKNOWN,
                "no such pairing request",
            ));
        };
        if status != "pending" {
            return Err(SaqrError::conflict(
                codes::NOT_PENDING,
                "this pairing request was already decided",
            ));
        }
        if u64_of(expires_at) <= now {
            tx.execute("UPDATE pairing_requests SET status = 'expired', decided_at = ?2 WHERE request_id = ?1", params![request_id, i64_of(now)])?;
            tx.commit()?;
            return Err(SaqrError::expired(
                codes::INVITATION_EXPIRED,
                "the pairing code expired before approval",
            ));
        }
        if let Some(typed) = typed {
            if !sas_matches(&sas, typed) {
                // Mismatch is terminal: nothing paired, request closed, full re-run required.
                tx.execute("UPDATE pairing_requests SET status = 'sas_mismatch', decided_at = ?2 WHERE request_id = ?1", params![request_id, i64_of(now)])?;
                emit(
                    &tx,
                    "DEVICE.PAIRING.REJECTED",
                    json!({"device_id": device_id, "status": "rejected", "requestId": request_id, "reason": "sas-mismatch"}),
                    Some(&device_id),
                )?;
                tx.commit()?;
                return Err(SaqrError::unauthenticated(
                    codes::SAS_MISMATCH,
                    "the codes did not match; pairing stopped",
                ));
            }
        }
        let consumed = tx.execute(
            "UPDATE invitations SET consumed_at = ?2 WHERE invitation_id = ?1 AND consumed_at IS NULL AND expires_at > ?2",
            params![invitation_id, i64_of(now)],
        )?;
        if consumed == 0 {
            return Err(SaqrError::conflict(
                codes::INVITATION_USED,
                "this pairing code was already used",
            ));
        }
        let prior = load_device(&tx, &device_id)?;
        if prior.as_ref().is_some_and(|d| d.status == "active") {
            return Err(SaqrError::conflict(
                codes::ALREADY_PAIRED,
                "this device is already paired",
            ));
        }
        let approved_subject: Option<String> = if device_kind == "desktop" {
            if remote_host_id.is_none() {
                return Err(bad_params("desktop peer approval requires `remoteHostId`"));
            }
            if typed.is_none() {
                return Err(SaqrError::unauthenticated(
                    codes::SAS_MISMATCH,
                    "confirm the pairing code to approve another computer",
                ));
            }
            let Some(local_owner) = self.owner_subject() else {
                return Err(SaqrError::unauthenticated(
                    codes::SIGN_IN_REQUIRED,
                    "sign in before approving another computer",
                ));
            };
            if let Some(explicit) = opt_str_param(p, "accountSubject") {
                if explicit != local_owner {
                    return Err(SaqrError::forbidden(
                        codes::PEER_OWNER_MISMATCH,
                        "cannot approve a computer signed in to a different account",
                    ));
                }
            }
            // Stamp `account_subject` strictly from the signed-in host's verified `owner_subject`
            // after mandatory SAS confirmation on both screens (host vouching, never wire claims).
            let _ = peer_subject;
            Some(local_owner)
        } else {
            // Phones are never stamped with an account subject and may never act as desktop peers.
            None
        };
        let generation = prior.as_ref().map_or(1, |d| d.generation + 1);
        let epoch = prior.as_ref().map_or(1, |d| d.envelope_epoch + 1);
        let peer_route: Option<String> = if device_kind == "desktop" {
            match opt_str_param(p, "peerRoute") {
                Some(r) => Some(validate_peer_route(r)?),
                None => None,
            }
        } else {
            None
        };
        tx.execute(
            &format!(
                "INSERT INTO devices ({DEVICE_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8, NULL, NULL, ?9, 1, 0, ?10, ?11, ?12, ?13)
                 ON CONFLICT (device_id) DO UPDATE SET label = excluded.label, platform = excluded.platform, jkt = excluded.jkt,
                   signing_public = excluded.signing_public, noise_public = excluded.noise_public, generation = excluded.generation,
                   status = 'active', approved_at = excluded.approved_at, revoked_at = NULL, envelope_epoch = excluded.envelope_epoch,
                   push_enabled = 1, repair_required = 0, device_kind = excluded.device_kind,
                   remote_host_id = excluded.remote_host_id, account_subject = excluded.account_subject,
                   peer_route = excluded.peer_route"
            ),
            params![device_id, label, platform, jkt, signing_public, noise_public, i64_of(generation), i64_of(now), i64_of(epoch), device_kind, remote_host_id, approved_subject, peer_route],
        )?;
        self.provision_envelope(&tx, &device_id, epoch, now)?;
        tx.execute("UPDATE pairing_requests SET status = 'approved', decided_at = ?2 WHERE request_id = ?1", params![request_id, i64_of(now)])?;
        tx.execute(
            "UPDATE pairing_requests SET status = 'superseded', decided_at = ?3 WHERE invitation_id = ?1 AND request_id != ?2 AND status = 'pending'",
            params![invitation_id, request_id, i64_of(now)],
        )?;
        let allowlist_generation = meta_bump(&tx, "allowlist_generation")?;
        let noise_fp = b64url_decode(&noise_public)
            .map(|k| fingerprint(&k))
            .unwrap_or_default();
        emit(
            &tx,
            "DEVICE.PAIRING.APPROVED",
            json!({"device_id": device_id, "status": "active", "label": label, "platform": platform, "jkt": jkt, "noiseFingerprint": noise_fp, "generation": generation, "approvedAt": now}),
            Some(&device_id),
        )?;
        let allowlist = allowlist_sync(&tx, allowlist_generation)?;
        tx.commit()?;
        Ok(json!({
            "deviceId": device_id,
            "status": "active",
            "generation": generation,
            "label": label,
            "allowlistGeneration": allowlist_generation,
            "relay": [allowlist],
        }))
    }

    /// Generates and stores (wrapped) a fresh per-device, per-epoch envelope secret.
    fn provision_envelope(
        &self,
        tx: &Transaction<'_>,
        device_id: &str,
        epoch: u64,
        now: u64,
    ) -> Result<()> {
        // Older epochs stay readable for one hold TTL so in-flight envelopes are not stranded.
        tx.execute(
            "UPDATE envelope_keys SET retire_after = ?2 WHERE device_id = ?1 AND retire_after IS NULL",
            params![device_id, i64_of(now + sealed::MAX_ENVELOPE_TTL_MS)],
        )?;
        let secret = Zeroizing::new(random_bytes::<32>());
        let wrapped = self
            .root
            .wrap(&ctx_envelope(device_id, epoch), secret.as_slice())?;
        tx.execute(
            "INSERT OR REPLACE INTO envelope_keys (device_id, epoch, wrapped_secret, created_at, retire_after) VALUES (?1, ?2, ?3, ?4, NULL)",
            params![device_id, i64_of(epoch), wrapped, i64_of(now)],
        )?;
        Ok(())
    }

    fn envelope_secret(
        &self,
        conn: &Connection,
        device_id: &str,
        epoch: u64,
        now: u64,
    ) -> Result<Zeroizing<[u8; 32]>> {
        let wrapped: Option<Vec<u8>> = conn
            .query_row(
                "SELECT wrapped_secret FROM envelope_keys WHERE device_id = ?1 AND epoch = ?2 AND (retire_after IS NULL OR retire_after > ?3)",
                params![device_id, i64_of(epoch), i64_of(now)],
                |r| r.get(0),
            )
            .optional()?;
        let wrapped = wrapped.ok_or_else(|| {
            SaqrError::unauthenticated(
                codes::ENVELOPE_EPOCH,
                "no envelope key for this device epoch",
            )
        })?;
        let plain = self
            .root
            .unwrap(&ctx_envelope(device_id, epoch), &wrapped)?;
        let arr: [u8; 32] = plain
            .as_slice()
            .try_into()
            .map_err(|_| SaqrError::internal("envelope secret has the wrong length"))?;
        Ok(Zeroizing::new(arr))
    }

    fn pair_reject(&self, p: &Value) -> Result<Value> {
        let request_id = str_param(p, "requestId")?;
        let now = self.now();
        let conn = self.db()?;
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT device_id, status FROM pairing_requests WHERE request_id = ?1",
                [request_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((device_id, status)) = row else {
            return Err(SaqrError::not_found(
                codes::REQUEST_UNKNOWN,
                "no such pairing request",
            ));
        };
        if status != "pending" {
            return Err(SaqrError::conflict(
                codes::NOT_PENDING,
                "this pairing request was already decided",
            ));
        }
        conn.execute("UPDATE pairing_requests SET status = 'rejected', decided_at = ?2 WHERE request_id = ?1", params![request_id, i64_of(now)])?;
        emit(
            &conn,
            "DEVICE.PAIRING.REJECTED",
            json!({"device_id": device_id, "status": "rejected", "requestId": request_id, "reason": "host"}),
            Some(&device_id),
        )?;
        Ok(json!({"requestId": request_id, "deviceId": device_id, "status": "rejected"}))
    }

    fn device_list(&self) -> Result<Value> {
        self.device_list_locked(&*self.db()?)
    }

    /// Local-only: updates a paired desktop peer's direct WebSocket route and/or shared envelope
    /// secret (obtained from a Noise IK session grant with the remote peer).
    fn peer_configure(&self, p: &Value) -> Result<Value> {
        let device_id = str_param(p, "deviceId")?;
        let owner = self.owner_subject();
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        let mut device = load_same_user_peer(&tx, device_id, owner.as_deref())?;
        if let Some(route_val) = p.get("peerRoute") {
            let route = match route_val {
                Value::Null => None,
                Value::String(s) => Some(validate_peer_route(s)?),
                _ => return Err(bad_params("`peerRoute` must be a string or null")),
            };
            write_peer_route(&tx, device_id, route.as_deref())?;
            device.peer_route = route;
        }
        if let Some(value) = p.get("envelopeSecret").filter(|v| !v.is_null()) {
            let secret: [u8; 32] = value
                .as_str()
                .and_then(b64url_array)
                .ok_or_else(|| bad_params("`envelopeSecret` must be a 32-byte base64url key"))?;
            let epoch = p
                .get("envelopeEpoch")
                .and_then(Value::as_u64)
                .filter(|&e| e >= 1)
                .ok_or_else(|| bad_params("`envelopeEpoch` must be >= 1"))?;
            self.write_peer_envelope_secret(&tx, device_id, epoch, &secret)?;
            device.envelope_epoch = epoch;
        }
        tx.commit()?;
        Ok(json!({
            "deviceId": device.device_id,
            "peerRoute": device.peer_route,
            "envelopeEpoch": device.envelope_epoch,
        }))
    }
    fn device_list_locked(&self, conn: &Connection) -> Result<Value> {
        let devices: Vec<DeviceRow> = {
            let mut stmt = conn.prepare(&format!(
                "SELECT {DEVICE_COLUMNS} FROM devices ORDER BY approved_at"
            ))?;
            let rows = stmt.query_map([], device_from_row)?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mem = self.mem()?;
        let items: Vec<Value> = devices
            .iter()
            .map(|d| {
                device_json(
                    d,
                    mem.sessions
                        .values()
                        .filter(|s| s.device_id == d.device_id)
                        .count(),
                )
            })
            .collect();
        Ok(json!({"devices": items, "hostName": self.host_label()}))
    }

    // ------------------------------------------------------------------------------------
    // Sessions and commands (D7-2)
    // ------------------------------------------------------------------------------------

    fn session_open(&self, message: &[u8]) -> Result<Value> {
        let now = self.now();
        let host_id = self.host_id()?;
        let mut responder =
            self.with_identity(|i| Responder::new(i.noise_secret(), &prologue(&host_id)))?;
        let (payload, rs) = responder.read_message1(message)?;
        let v: Value = serde_json::from_slice(&payload)
            .map_err(|_| bad_params("session request is not JSON"))?;
        if v.get("t").and_then(Value::as_str) != Some("session.open") {
            return Err(bad_params("expected a session request"));
        }
        let device_id = str_param(&v, "deviceId")?;
        let device = {
            let conn = self.db()?;
            match load_device(&conn, device_id)? {
                Some(d) => d,
                None => {
                    let status: Option<String> = conn
                        .query_row(
                            "SELECT status FROM pairing_requests WHERE device_id = ?1 ORDER BY created_at DESC LIMIT 1",
                            [device_id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    return Err(match status.as_deref() {
                        Some("pending") => SaqrError::forbidden(
                            codes::PAIRING_PENDING,
                            "waiting for host approval",
                        ),
                        Some("rejected" | "sas_mismatch") => SaqrError::forbidden(
                            codes::PAIRING_REJECTED,
                            "the host rejected this device",
                        ),
                        _ => SaqrError::forbidden(
                            codes::DEVICE_UNKNOWN,
                            "this device is not paired with the host",
                        ),
                    });
                }
            }
        };
        check_admission(&device)?;
        if device.noise_public != b64url(&rs) {
            return Err(SaqrError::unauthenticated(
                codes::DEVICE_KEY_MISMATCH,
                "the session key is not the approved device key",
            ));
        }
        // Only the holder of a paired device's key spends the host's session budget.
        self.rate_limit_session_open(now)?;
        let session_htu = htu(&host_id, "session");
        let proof = verify_proof(
            str_param(&v, "dpop")?,
            &VerifyOptions {
                method: "POST",
                url: &session_htu,
                now_ms: now,
                max_age_ms: self.cfg.dpop_max_age_ms,
                max_future_skew_ms: self.cfg.dpop_future_skew_ms,
                expected_jkt: Some(&device.jkt),
                expected_nonce: None,
                expected_ath: None,
            },
        )?;
        self.mem()?
            .replay
            .check_and_record(&proof.jkt, &proof.jti, now)?;

        let resume = {
            let executor = self.executor.read().map_err(|_| poisoned())?.clone();
            executor.and_then(|e| e.cursor()).map(|(store_id, head)| {
                plan_resume(
                    opt_str_param(&v, "storeId"),
                    v.get("afterSeq").and_then(Value::as_u64),
                    &store_id,
                    head,
                )
            })
        };
        let secret = {
            let conn = self.db()?;
            // Re-check under the writer lock (a revocation may have landed meanwhile).
            let current = load_device(&conn, device_id)?.ok_or_else(|| {
                SaqrError::forbidden(codes::DEVICE_UNKNOWN, "device is not paired")
            })?;
            check_admission(&current)?;
            if current.generation != device.generation {
                return Err(SaqrError::forbidden(
                    codes::DEVICE_FENCED,
                    "the device generation changed; reconnect",
                ));
            }
            let secret = self.envelope_secret(&conn, device_id, current.envelope_epoch, now)?;
            conn.execute(
                "UPDATE devices SET last_seen_at = ?2 WHERE device_id = ?1",
                params![device_id, i64_of(now)],
            )?;
            emit(
                &conn,
                "DEVICE.SESSION.STARTED",
                json!({"device_id": device_id, "status": "active", "generation": device.generation, "lastSessionAt": now}),
                Some(device_id),
            )?;
            secret
        };
        let session_id = random_id::<16>();
        let binding_nonce = random_id::<16>();
        let route_generation = self.mem()?.routes.generation();
        let grant = json!({
            "t": "session.ok",
            "sessionId": session_id,
            "generation": device.generation,
            "bindingNonce": binding_nonce,
            "routeGeneration": route_generation,
            "envelope": {"epoch": device.envelope_epoch, "secret": b64url(secret.as_slice())},
            "resume": resume,
        });
        let grant_bytes = Zeroizing::new(serde_json::to_vec(&grant).unwrap_or_default());
        let (m2, transport) = responder.write_message2(&grant_bytes)?;
        let ath = ath_for(&transport.handshake_hash());
        {
            // Checked again right before the session exists, under the database lock a revoke
            // holds while it sweeps sessions: a revoke that landed since the check above wins.
            let conn = self.db()?;
            let current = load_device(&conn, device_id)?.ok_or_else(|| {
                SaqrError::forbidden(codes::DEVICE_UNKNOWN, "device is not paired")
            })?;
            check_admission(&current)?;
            if current.generation != device.generation {
                return Err(SaqrError::forbidden(
                    codes::DEVICE_FENCED,
                    "the device generation changed; reconnect",
                ));
            }
            self.mem()?.sessions.insert(
                session_id.clone(),
                Session {
                    device_id: device_id.to_owned(),
                    generation: device.generation,
                    jkt: device.jkt.clone(),
                    transport,
                    reassembler: Reassembler::new(self.cfg.reassembly_timeout_ms),
                    binding_nonce,
                    ath,
                },
            );
        }
        Ok(json!({
            "sessionId": session_id,
            "deviceId": device_id,
            "generation": device.generation,
            "message": b64url(&m2),
        }))
    }

    /// One batch of Noise records on a live session.
    fn frame(&self, session_id: &str, wire: &[u8]) -> Result<Value> {
        let now = self.now();
        let host_id = self.host_id()?;
        // Phase 1: authenticate, reassemble, authorize.
        let (command, proof_jti, jkt) = {
            let mut mem = self.mem()?;
            let Memory {
                sessions, replay, ..
            } = &mut *mem;
            let session = sessions.get_mut(session_id).ok_or_else(|| {
                SaqrError::unauthenticated(codes::SESSION_UNKNOWN, "no such session; reconnect")
            })?;
            let records = match split_records(wire) {
                Ok(r) => r,
                Err(e) => {
                    sessions.remove(session_id);
                    return Err(e);
                }
            };
            let mut complete = None;
            for r in records {
                match session.reassembler.push(&mut session.transport, r, now) {
                    Ok(Some(f)) => complete = Some(f),
                    Ok(None) => {}
                    Err(e) => {
                        // Out-of-order, duplicate or garbled records tear the connection down.
                        sessions.remove(session_id);
                        return Err(e);
                    }
                }
            }
            let Some(frame) = complete else {
                return Ok(json!({"records": "", "pending": true}));
            };
            let v: Value = match serde_json::from_slice(&frame) {
                Ok(v) => v,
                Err(_) => {
                    sessions.remove(session_id);
                    return Err(SaqrError::invalid(
                        codes::FRAME_MALFORMED,
                        "command frame is not JSON",
                    ));
                }
            };
            let method = str_param(&v, "method")?.to_owned();
            let command_id = str_param(&v, "commandId")?.to_owned();
            if !is_handle(&command_id, 8, 64) {
                return Err(bad_params("`commandId` is malformed"));
            }
            allowlist::check_live(&method)?;
            let rpc_htu = htu(&host_id, "rpc");
            let proof = verify_proof(
                str_param(&v, "dpop")?,
                &VerifyOptions {
                    method: "POST",
                    url: &rpc_htu,
                    now_ms: now,
                    max_age_ms: self.cfg.dpop_max_age_ms,
                    max_future_skew_ms: self.cfg.dpop_future_skew_ms,
                    expected_jkt: Some(&session.jkt),
                    expected_nonce: Some(&session.binding_nonce),
                    expected_ath: Some(&session.ath),
                },
            )?;
            replay.check_and_record(&proof.jkt, &proof.jti, now)?;
            (
                RemoteCommand {
                    device_id: session.device_id.clone(),
                    device_label: String::new(),
                    command_id,
                    method,
                    params: v.get("params").cloned().unwrap_or(Value::Null),
                    origin: Origin::Live,
                    generation: session.generation,
                },
                proof.jti,
                session.jkt.clone(),
            )
        };
        let _ = (proof_jti, jkt);
        // Phase 2: fence + dedup + execute under the writer lock.
        let receipt = match self.commit(&command, now) {
            Ok(r) => r,
            Err(e) => {
                if matches!(
                    e.code,
                    codes::DEVICE_REVOKED
                        | codes::DEVICE_FENCED
                        | codes::DEVICE_UNKNOWN
                        | codes::DEVICE_REPAIR_REQUIRED
                ) {
                    self.mem()?.sessions.remove(session_id);
                }
                return Err(e);
            }
        };
        // Phase 3: encrypt the reply on the same session.
        let mut mem = self.mem()?;
        let session = mem.sessions.get_mut(session_id).ok_or_else(|| {
            SaqrError::unauthenticated(codes::SESSION_UNKNOWN, "the session closed")
        })?;
        let records = seal_frame(
            &mut session.transport,
            &serde_json::to_vec(&receipt).unwrap_or_default(),
        )?;
        let mut reply = json!({"records":b64url(&encode_records(&records))});
        if command.method == "events.resume" {
            reply["subscribed"] = json!(command.params["subscribe"] == true);
            reply["storeId"] = receipt["result"]["storeId"].clone();
            reply["seq"] = receipt["result"]["seq"].clone();
        }
        Ok(reply)
    }

    /// Seal the next incremental event page for a previously authenticated subscription.
    pub fn event_update(
        &self,
        id: &str,
        store_id: &str,
        after: u64,
    ) -> Result<Option<(Vec<u8>, String, u64)>> {
        let executor = self
            .executor
            .read()
            .map_err(|_| poisoned())?
            .clone()
            .ok_or_else(|| SaqrError::internal("no executor"))?;
        if executor
            .cursor()
            .is_some_and(|(store, seq)| store == store_id && seq == after)
        {
            return Ok(None);
        }
        let command = {
            let mem = self.mem()?;
            let session = mem.sessions.get(id).ok_or_else(|| {
                SaqrError::unauthenticated(codes::SESSION_UNKNOWN, "session closed")
            })?;
            RemoteCommand {
                device_id: session.device_id.clone(),
                device_label: String::new(),
                generation: session.generation,
                origin: Origin::Live,
                method: "events.resume".into(),
                params: json!({"storeId":store_id,"after_seq":after}),
                command_id: uuid::Uuid::now_v7().to_string(),
            }
        };
        let receipt = self.commit(&command, self.now())?;
        let mut mem = self.mem()?;
        let session = mem
            .sessions
            .get_mut(id)
            .ok_or_else(|| SaqrError::unauthenticated(codes::SESSION_UNKNOWN, "session closed"))?;
        let result = &receipt["result"];
        let store = result["storeId"]
            .as_str()
            .ok_or_else(|| SaqrError::internal("missing store ID"))?;
        let seq = result["seq"]
            .as_u64()
            .ok_or_else(|| SaqrError::internal("missing event cursor"))?;
        let records = seal_frame(&mut session.transport, receipt.to_string().as_bytes())?;
        Ok(Some((encode_records(&records), store.into(), seq)))
    }

    /// Generation fence, durable dedup and execution (shared by live and held commands).
    ///
    /// The checks and the receipt lookup run under the `saqr.sqlite` lock, which is released
    /// before the command executes, so a slow command never blocks revoke, pairing, other
    /// sessions or a re-entrant Saqr call. An in-flight claim keeps a concurrent duplicate from
    /// running twice: it waits, then sees the first command's receipt. A durable reservation
    /// does the same across a crash or an executor panic: the duplicate gets
    /// `COMMAND.INTERRUPTED`, never a second run.
    fn commit(&self, command: &RemoteCommand, now: u64) -> Result<Value> {
        let digest = request_digest(&command.method, &command.params);
        loop {
            let (device_label, claim) = {
                let conn = self.db()?;
                let device = load_device(&conn, &command.device_id)?.ok_or_else(|| {
                    SaqrError::forbidden(
                        codes::DEVICE_UNKNOWN,
                        "this device is not paired with the host",
                    )
                })?;
                check_admission(&device)?;
                if device.generation != command.generation {
                    return Err(SaqrError::forbidden(
                        codes::DEVICE_FENCED,
                        "the command targets a fenced device generation",
                    ));
                }
                if device.device_kind == "desktop" && !command.method.starts_with("peer.") {
                    return Err(SaqrError::forbidden(
                        codes::METHOD_FORBIDDEN,
                        "paired computers may only exchange project peer messages",
                    ));
                }
                if command.method.starts_with("peer.") {
                    check_desktop_peer(&device)?;
                    let owner = self.owner_subject();
                    let Some(expected) = owner.as_deref().filter(|s| !s.trim().is_empty()) else {
                        return Err(SaqrError::unauthenticated(
                            codes::SIGN_IN_REQUIRED,
                            "sign in to receive peer messages from your other computers",
                        ));
                    };
                    if device.account_subject.as_deref() != Some(expected) {
                        return Err(SaqrError::forbidden(
                            codes::PEER_OWNER_MISMATCH,
                            "refused peer message from a computer not belonging to your signed-in account",
                        ));
                    }
                }
                let key = (command.device_id.clone(), command.command_id.clone());
                // A run of this id still going: wait for it, then check again from the top (its
                // receipt, or a revoke). Every method, reads included.
                let running = self
                    .in_flight
                    .lock()
                    .map_err(|_| poisoned())?
                    .get(&key)
                    .cloned();
                if let Some(running) = running {
                    drop(conn);
                    running.wait();
                    continue;
                }
                // A reservation with nothing running: an earlier run of this id stopped mid-way
                // (a panic here, or a restart). It becomes its "interrupted" receipt now.
                settle_reservations(&conn, Some((&key.0, &key.1)))?;
                // Every method, reads included, goes through the receipt check: a command id
                // names one request for good.
                let existing: Option<(String, Option<String>)> = conn
                    .query_row(
                        "SELECT receipt, request_digest FROM receipts WHERE device_id = ?1 AND command_id = ?2",
                        params![command.device_id, command.command_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((stored, stored_digest)) = existing {
                    // A row written before digests were stored can't show it is the same
                    // request, so it fails closed like a different one.
                    if !stored_digest.is_some_and(|d| same_digest(&d, &digest)) {
                        return Err(SaqrError::conflict(
                            codes::COMMAND_ID_REUSED,
                            "this command id was already used for a different command",
                        ));
                    }
                    let mut receipt: Value = serde_json::from_str(&stored).unwrap_or(Value::Null);
                    if receipt["status"] == "interrupted" {
                        return Err(SaqrError::conflict(
                            codes::COMMAND_INTERRUPTED,
                            "this command stopped before it finished, so its outcome is unknown; refresh, then send it again with a new command id",
                        ));
                    }
                    receipt["duplicate"] = json!(true);
                    return Ok(receipt);
                }
                let read_result = match command.method.as_str() {
                    "device.list" => Some(crate::allowlist::device_list_reply(
                        &self.device_list_locked(&conn)?,
                    )),
                    "command.status" => {
                        let id = str_param(&command.params, "commandId")?;
                        // A command cut off in this process reads as interrupted, as it would
                        // after a restart; one still running has no receipt yet.
                        let target = (command.device_id.clone(), id.to_owned());
                        let target_running = self
                            .in_flight
                            .lock()
                            .map_err(|_| poisoned())?
                            .contains_key(&target);
                        if !target_running {
                            settle_reservations(&conn, Some((&target.0, &target.1)))?;
                        }
                        let stored: Option<String> = conn
                            .query_row(
                                "SELECT receipt FROM receipts WHERE device_id=?1 AND command_id=?2",
                                params![command.device_id, id],
                                |row| row.get(0),
                            )
                            .optional()?;
                        let result = stored
                            .map(|text| serde_json::from_str::<Value>(&text))
                            .transpose()
                            .map_err(|_| SaqrError::internal("invalid stored receipt"))?;
                        Some(json!({"receipt":result}))
                    }
                    _ => None,
                };
                if let Some(result) = read_result {
                    return Ok(
                        json!({"commandId":command.command_id,"deviceId":command.device_id,"status":"committed","committedAt":now,"duplicate":false,"origin":command.origin,"result":result}),
                    );
                }
                // Still under the database lock, so no other run of this id started since the
                // check above (claims are taken under it).
                let mut table = self.in_flight.lock().map_err(|_| poisoned())?;
                let recorded = !unrecorded_read(&command.method);
                if recorded {
                    let interrupted = json!({
                        "commandId": command.command_id,
                        "deviceId": command.device_id,
                        "status": "interrupted",
                        "origin": command.origin,
                        "committedAt": now,
                        "result": null,
                        "duplicate": false,
                    });
                    conn.execute(
                        "INSERT INTO reservations (device_id, command_id, generation, request_digest, receipt, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![command.device_id, command.command_id, i64_of(command.generation), digest, interrupted.to_string(), i64_of(now)],
                    )?;
                }
                let flight = Arc::new(InFlight::default());
                table.insert(key.clone(), flight.clone());
                (
                    device.label.clone(),
                    InFlightClaim {
                        saqr: self,
                        key,
                        flight,
                        recorded,
                    },
                )
            };
            let executor = match self.executor.read().map_err(|_| poisoned()).and_then(|e| {
                e.clone()
                    .ok_or_else(|| SaqrError::internal("no command executor is installed"))
            }) {
                Ok(executor) => executor,
                Err(e) => {
                    // Nothing ran: the id stays free for a retry, not `COMMAND.INTERRUPTED`.
                    claim.release_reservation();
                    return Err(e);
                }
            };
            let mut verified_command = command.clone();
            verified_command.device_label = device_label;
            let result = match executor.execute(&verified_command) {
                Ok(result) => result,
                Err(e) => {
                    // A refused or failed command may be sent again under the same id.
                    claim.release_reservation();
                    return Err(e);
                }
            };
            let receipt = json!({
                "commandId": command.command_id,
                "deviceId": command.device_id,
                "status": "committed",
                "origin": command.origin,
                "committedAt": now,
                "result": result,
                "duplicate": false,
            });
            if !claim.recorded {
                return Ok(receipt);
            }
            {
                let mut conn = self.db()?;
                let tx = conn.transaction()?;
                tx.execute(
                    "INSERT INTO receipts (device_id, command_id, generation, receipt, created_at, request_digest) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![command.device_id, command.command_id, i64_of(command.generation), receipt.to_string(), i64_of(now), digest],
                )?;
                tx.execute(
                    "DELETE FROM reservations WHERE device_id = ?1 AND command_id = ?2",
                    params![command.device_id, command.command_id],
                )?;
                tx.execute(
                    "UPDATE devices SET last_seen_at = ?2 WHERE device_id = ?1",
                    params![command.device_id, i64_of(now)],
                )?;
                tx.commit()?;
            }
            // The receipt is stored before the claim is released, so a waiting duplicate finds it.
            drop(claim);
            return Ok(receipt);
        }
    }

    /// An offline envelope (held by the relay or retried directly by the phone).
    fn envelope_ingest(&self, frame: &[u8]) -> Result<Value> {
        let now = self.now();
        let host_id = self.host_id()?;
        let parsed = sealed::parse(frame)?;
        if !matches!(parsed.purpose, Purpose::PhoneToHost | Purpose::DesktopPeer) {
            return Err(SaqrError::invalid(
                codes::ENVELOPE_PURPOSE,
                "not a phone-to-host or desktop-peer envelope",
            ));
        }
        if parsed.header.host_id != host_id {
            return Err(SaqrError::invalid(
                codes::ENVELOPE_ROUTING,
                "the envelope is addressed to another host",
            ));
        }
        let command_id = parsed
            .header
            .command_id
            .clone()
            .filter(|_| parsed.header.holdable)
            .ok_or_else(|| {
                SaqrError::invalid(
                    codes::ENVELOPE_MALFORMED,
                    "offline envelopes must be holdable commands",
                )
            })?;
        let device_id = parsed.header.device_id.clone();
        let (device, secret) = {
            let conn = self.db()?;
            let device = load_device(&conn, &device_id)?.ok_or_else(|| {
                SaqrError::forbidden(
                    codes::DEVICE_UNKNOWN,
                    "this device is not paired with the host",
                )
            })?;
            check_admission(&device)?;
            if parsed.purpose == Purpose::DesktopPeer {
                check_desktop_peer(&device)?;
            } else if device.device_kind != "phone" {
                // A paired computer may not pose as a phone to reach non-peer methods.
                return Err(SaqrError::forbidden(
                    codes::ENVELOPE_PURPOSE,
                    "only phones may send phone-to-host envelopes",
                ));
            }
            let secret = self.envelope_secret(&conn, &device_id, u64::from(parsed.epoch), now)?;
            (device, secret)
        };
        let plain = parsed.open(&secret, now)?; // authenticate before parsing the command
                                                // Only an envelope sealed with a paired device's secret spends the ingest budget.
        self.rate_limit_envelope_ingest(now)?;
        let body: Value = serde_json::from_slice(&plain).map_err(|_| {
            SaqrError::invalid(codes::ENVELOPE_MALFORMED, "envelope body is not JSON")
        })?;
        let same = |k: &str, expected: &str| body.get(k).and_then(Value::as_str) == Some(expected);
        if !same("hostId", &host_id)
            || !same("deviceId", &device_id)
            || !same("commandId", &command_id)
            || body.get("expiresAt").and_then(Value::as_u64) != Some(parsed.expires_at_ms)
        {
            return Err(SaqrError::invalid(
                codes::ENVELOPE_ROUTING,
                "the envelope body does not match its routing",
            ));
        }
        let generation = body
            .get("expectedGeneration")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                SaqrError::invalid(
                    codes::ENVELOPE_MALFORMED,
                    "the envelope lacks an expected generation",
                )
            })?;
        let method = str_param(&body, "method")?.to_owned();
        if parsed.purpose == Purpose::DesktopPeer && !method.starts_with("peer.") {
            return Err(SaqrError::forbidden(
                codes::METHOD_FORBIDDEN,
                "desktop peer envelopes may only carry peer.* methods",
            ));
        }
        allowlist::check_offline(&method)?;
        let receipt = self.commit(
            &RemoteCommand {
                device_id: device_id.clone(),
                device_label: device.label.clone(),
                command_id: command_id.clone(),
                method,
                params: body.get("params").cloned().unwrap_or(Value::Null),
                origin: Origin::Held,
                generation,
            },
            now,
        )?;
        let duplicate = receipt["duplicate"].as_bool().unwrap_or(false);
        // A host-to-phone sealed copy of the receipt (opaque to the relay).
        let sealed_receipt = {
            let conn = self.db()?;
            let current = self.envelope_secret(&conn, &device_id, device.envelope_epoch, now)?;
            let header = FrameHeader {
                v: 1,
                host_id: host_id.clone(),
                device_id: device_id.clone(),
                frame_type: FrameType::Response,
                holdable: false,
                command_id: Some(command_id.clone()),
                dedupe_key: None,
            };
            let epoch = u32::try_from(device.envelope_epoch).unwrap_or(u32::MAX);
            let receipt_purpose = if parsed.purpose == Purpose::DesktopPeer {
                Purpose::DesktopPeer
            } else {
                Purpose::HostToPhone
            };
            sealed::seal(
                &current,
                &header,
                receipt_purpose,
                epoch,
                now + 24 * 60 * 60 * 1000,
                &serde_json::to_vec(&receipt).unwrap_or_default(),
            )?
        };
        let dedupe_key = parsed.header.dedupe_key().unwrap_or(&command_id).to_owned();
        Ok(json!({
            "receipt": receipt,
            "duplicate": duplicate,
            "ack": {"t": "ack", "acks": [{"deviceId": device_id, "dedupeKey": dedupe_key}]},
            "sealedReceipt": b64url(&sealed_receipt),
        }))
    }

    // ------------------------------------------------------------------------------------
    // Revocation and push hints (D7-1)
    // ------------------------------------------------------------------------------------

    fn revoke(&self, device_id: &str) -> Result<Value> {
        let now = self.now();
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        let device = load_device(&tx, device_id)?
            .ok_or_else(|| SaqrError::not_found(codes::DEVICE_UNKNOWN, "no such device"))?;
        if device.status == "revoked" {
            return Ok(
                json!({"deviceId": device_id, "status": "revoked", "generation": device.generation, "alreadyRevoked": true, "sessionsClosed": 0}),
            );
        }
        let fenced = device.generation;
        let generation = fenced + 1;
        tx.execute(
            "UPDATE devices SET status = 'revoked', revoked_at = ?2, generation = ?3, push_enabled = 0 WHERE device_id = ?1",
            params![device_id, i64_of(now), i64_of(generation)],
        )?;
        // Crypto-shred: held envelopes for this device can never be opened again.
        tx.execute(
            "DELETE FROM envelope_keys WHERE device_id = ?1",
            [device_id],
        )?;
        tx.execute(
            "UPDATE devices SET peer_relay_key = NULL, peer_relay_handle = NULL WHERE device_id = ?1",
            [device_id],
        )?;
        tx.execute(
            "UPDATE pairing_requests SET status = 'revoked', decided_at = ?2 WHERE device_id = ?1 AND status = 'pending'",
            params![device_id, i64_of(now)],
        )?;
        let allowlist_generation = meta_bump(&tx, "allowlist_generation")?;
        emit(
            &tx,
            "DEVICE.ACCESS.REVOKED",
            json!({"device_id": device_id, "status": "revoked", "revokedAt": now, "generation": generation, "fencedGeneration": fenced}),
            Some(device_id),
        )?;
        let sync = allowlist_sync(&tx, allowlist_generation)?;
        tx.commit()?;
        // Authoritative fence committed; now close live sessions and forget DPoP state.
        // The database lock is held while sessions are swept, so a session_open that checked
        // the device before this revoke can't insert its session after the sweep.
        let ids: Vec<String> = {
            let mut mem = self.mem()?;
            let ids: Vec<String> = mem
                .sessions
                .iter()
                .filter(|(_, s)| s.device_id == device_id)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &ids {
                mem.sessions.remove(id);
            }
            mem.replay.forget(&device.jkt);
            ids
        };
        drop(conn);
        let sessions_closed = ids.len();
        // Never under a lock: the hook's listeners may call back into Saqr.
        self.notify_closed(SessionsClosed {
            reason: codes::DEVICE_REVOKED,
            sessions: ids
                .into_iter()
                .map(|id| (id, device_id.to_owned()))
                .collect(),
            revoked_device: Some(device_id.to_owned()),
        });
        Ok(json!({
            "deviceId": device_id,
            "status": "revoked",
            "generation": generation,
            "fencedGeneration": fenced,
            "sessionsClosed": sessions_closed,
            "pushStopped": true,
            "purgePlan": {
                "retryable": true,
                "relay": [{"t": "allowlist.revoke", "deviceId": device_id}, sync],
            },
        }))
    }

    /// A content-free `{ wakeCode }` hint for an admitted device (never for revoked ones).
    fn wake_hint(&self, device_id: &str) -> Result<Value> {
        let conn = self.db()?;
        let device = load_device(&conn, device_id)?
            .ok_or_else(|| SaqrError::not_found(codes::DEVICE_UNKNOWN, "no such device"))?;
        check_admission(&device)?;
        if !device.push_enabled {
            return Err(SaqrError::forbidden(
                codes::DEVICE_REVOKED,
                "push hints are disabled for this device",
            ));
        }
        Ok(json!({"deviceId": device_id, "payload": {"wakeCode": random_id::<16>()}}))
    }

    // ------------------------------------------------------------------------------------
    // Recovery (D7-6)
    // ------------------------------------------------------------------------------------

    fn backup_export(&self, p: &Value) -> Result<Value> {
        let passphrase = Zeroizing::new(str_param(p, "passphrase")?.to_owned());
        let params = match p.get("params") {
            Some(v) if !v.is_null() => serde_json::from_value::<KdfParams>(v.clone())
                .map_err(|_| bad_params("`params` is malformed"))?,
            _ => self.cfg.backup_params,
        };
        let include_registry = bool_param(p, "includeRegistry");
        let now = self.now();
        let conn = self.db()?;
        let registry = if include_registry {
            let generation = meta_u64(&conn, "allowlist_generation")?;
            let devices: Vec<RegistryDevice> = {
                let mut stmt = conn.prepare(&format!("SELECT {DEVICE_COLUMNS} FROM devices WHERE status = 'active' ORDER BY device_id"))?;
                let rows = stmt.query_map([], device_from_row)?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .map(|d| RegistryDevice {
                        device_id: d.device_id,
                        label: d.label,
                        platform: d.platform,
                        jkt: d.jkt,
                        signing_public: d.signing_public,
                        noise_public: d.noise_public,
                        generation: d.generation,
                    })
                    .collect()
            };
            Some(self.with_identity(|i| RegistrySnapshot::sign(i, generation, now, devices))?)
        } else {
            None
        };
        let container = {
            let id = self.identity.read().map_err(|_| poisoned())?;
            backup::export(&id, registry, &passphrase, params, now)?
        };
        let host_id = self.host_id()?;
        emit(
            &conn,
            "REMOTE.BACKUP.EXPORTED",
            json!({"hostId": host_id, "includesRegistry": include_registry, "bytes": container.len(), "params": params}),
            None,
        )?;
        Ok(json!({
            "container": b64url(&container),
            "bytes": container.len(),
            "params": params,
            "hostId": host_id,
            "includesRegistry": include_registry,
        }))
    }

    fn backup_restore(&self, p: &Value) -> Result<Value> {
        let container = bytes_param(p, "container")?;
        let passphrase = Zeroizing::new(str_param(p, "passphrase")?.to_owned());
        let restore_registry = bool_param(p, "restoreRegistry");
        let bundle = backup::open(&container, &passphrase)?;
        let preview = json!({
            "hostId": bundle.identity.host_id(),
            "signingFingerprint": bundle.identity.signing_fingerprint(),
            "noiseFingerprint": bundle.identity.noise_fingerprint(),
            "createdAt": bundle.created_at_ms,
            "includesRegistry": bundle.registry.is_some(),
        });
        if !bool_param(p, "confirm") {
            return Err(SaqrError::invalid(
                codes::BACKUP_CONFIRM,
                "restoring replaces this host's identity; confirm locally to continue",
            )
            .with_data(preview));
        }
        let registry = if restore_registry {
            let r = bundle.registry.clone().ok_or_else(|| {
                SaqrError::invalid(
                    codes::BACKUP_REGISTRY,
                    "this backup has no approval registry",
                )
            })?;
            r.verify(&bundle.identity)?;
            Some(r)
        } else {
            None
        };
        let now = self.now();
        // Acquire locks in canonical order (`conn` -> `mem` -> `identity`) before mutating SQLite
        // so a poisoned in-memory lock fails without persisting a partial restore.
        let mut conn = self.db()?;
        let mut mem = self.mem()?;
        let mut identity = self.identity.write().map_err(|_| poisoned())?;
        let tx = conn.transaction()?;
        let old_epoch: i64 = tx.query_row(
            "SELECT identity_epoch FROM host_identity WHERE id = 1",
            [],
            |r| r.get(0),
        )?;
        let identity_epoch = u64_of(old_epoch) + 1;
        store_identity(&tx, &self.root, &bundle.identity, identity_epoch, now)?;
        // Old routing tokens and live session keys die with the old epoch.
        let routing_epoch = meta_bump(&tx, "routing_epoch")?;
        tx.execute(
            "UPDATE invitations SET consumed_at = ?1 WHERE consumed_at IS NULL",
            [i64_of(now)],
        )?;
        tx.execute("UPDATE pairing_requests SET status = 'superseded', decided_at = ?1 WHERE status = 'pending'", [i64_of(now)])?;
        let existing: Vec<DeviceRow> = {
            let mut stmt = tx.prepare(&format!("SELECT {DEVICE_COLUMNS} FROM devices"))?;
            let rows = stmt.query_map([], device_from_row)?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let mut restored = 0usize;
        let mut repair = 0usize;
        tx.execute("DELETE FROM envelope_keys", [])?;
        // Relay device keys were wrapped with the old root and paired against the old keys;
        // every peer must be paired again to use the relay.
        tx.execute(
            "UPDATE devices SET peer_relay_key = NULL, peer_relay_handle = NULL",
            [],
        )?;
        let in_registry = |d: &DeviceRow| {
            registry.as_ref().and_then(|r| {
                r.devices.iter().find(|x| {
                    x.device_id == d.device_id && x.noise_public == d.noise_public && x.jkt == d.jkt
                })
            })
        };
        for d in &existing {
            if d.status == "revoked" {
                continue; // revocations survive a restore
            }
            let generation = d.generation + 1;
            let epoch = d.envelope_epoch + 1;
            if in_registry(d).is_some() {
                tx.execute(
                    "UPDATE devices SET status = 'active', generation = ?2, envelope_epoch = ?3, repair_required = 0 WHERE device_id = ?1",
                    params![d.device_id, i64_of(generation), i64_of(epoch)],
                )?;
                self.provision_envelope(&tx, &d.device_id, epoch, now)?;
                emit(
                    &tx,
                    "DEVICE.ACCESS.RESTORED",
                    json!({"device_id": d.device_id, "status": "active", "generation": generation}),
                    Some(&d.device_id),
                )?;
                restored += 1;
            } else {
                tx.execute(
                    "UPDATE devices SET status = 'repair_required', generation = ?2, envelope_epoch = ?3, repair_required = 1, push_enabled = 0 WHERE device_id = ?1",
                    params![d.device_id, i64_of(generation), i64_of(epoch)],
                )?;
                emit(
                    &tx,
                    "DEVICE.ACCESS.RESTORED",
                    json!({"device_id": d.device_id, "status": "repair_required", "generation": generation}),
                    Some(&d.device_id),
                )?;
                repair += 1;
            }
        }
        // Registry devices unknown to this (fresh) host are re-admitted from the verified snapshot.
        if let Some(r) = &registry {
            for x in &r.devices {
                if existing.iter().any(|d| d.device_id == x.device_id) {
                    continue;
                }
                let generation = x.generation + 1;
                tx.execute(
                    &format!("INSERT INTO devices ({DEVICE_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8, NULL, NULL, 1, 1, 0, 'phone', NULL, NULL, NULL)"),
                    params![x.device_id, x.label, x.platform, x.jkt, x.signing_public, x.noise_public, i64_of(generation), i64_of(now)],
                )?;
                self.provision_envelope(&tx, &x.device_id, 1, now)?;
                emit(
                    &tx,
                    "DEVICE.ACCESS.RESTORED",
                    json!({"device_id": x.device_id, "status": "active", "generation": generation}),
                    Some(&x.device_id),
                )?;
                restored += 1;
            }
        }
        let allowlist_generation = meta_bump(&tx, "allowlist_generation")?;
        emit(
            &tx,
            "REMOTE.IDENTITY.RESTORED",
            json!({"hostId": bundle.identity.host_id(), "identityEpoch": identity_epoch, "routingEpoch": routing_epoch, "devicesRestored": restored, "devicesRequiringRepair": repair}),
            None,
        )?;
        let sync = allowlist_sync(&tx, allowlist_generation)?;
        tx.commit()?;
        let sessions: Vec<(String, String)> = mem
            .sessions
            .drain()
            .map(|(id, s)| (id, s.device_id))
            .collect();
        mem.replay = ReplayCache::new(
            self.cfg.dpop_max_age_ms + self.cfg.dpop_future_skew_ms,
            1024,
            4096,
        );
        *identity = bundle.identity;
        drop(identity);
        drop(mem);
        drop(conn);
        let sessions_closed = sessions.len();
        self.notify_closed(SessionsClosed {
            reason: codes::DEVICE_REPAIR_REQUIRED,
            sessions,
            revoked_device: None,
        });
        let mut out = preview;
        out["identityEpoch"] = json!(identity_epoch);
        out["routingEpoch"] = json!(routing_epoch);
        out["devicesRestored"] = json!(restored);
        out["devicesRequiringRepair"] = json!(repair);
        out["sessionsClosed"] = json!(sessions_closed);
        out["relay"] = json!([sync]);
        Ok(out)
    }
}

/// Admission: active, not awaiting re-pair.
fn check_admission(d: &DeviceRow) -> Result<()> {
    match d.status.as_str() {
        "active" if !d.repair_required => Ok(()),
        "revoked" => Err(SaqrError::forbidden(
            codes::DEVICE_REVOKED,
            "this device was revoked; pair again",
        )),
        _ => Err(SaqrError::forbidden(
            codes::DEVICE_REPAIR_REQUIRED,
            "the host identity was restored; pair this device again",
        )),
    }
}

/// Only paired desktop peers with a remote host identity may exchange project peer messages.
fn check_desktop_peer(d: &DeviceRow) -> Result<()> {
    if d.device_kind != "desktop" || d.remote_host_id.is_none() {
        return Err(SaqrError::forbidden(
            codes::PEER_OWNER_MISMATCH,
            "only paired desktop computers may exchange project peer messages",
        ));
    }
    Ok(())
}

fn load_same_user_peer(
    conn: &Connection,
    device_id: &str,
    expected_owner_subject: Option<&str>,
) -> Result<DeviceRow> {
    let Some(owner) = expected_owner_subject.filter(|s| !s.trim().is_empty()) else {
        return Err(SaqrError::unauthenticated(
            codes::SIGN_IN_REQUIRED,
            "sign in to message projects on your other computers",
        ));
    };
    let device = load_device(conn, device_id)?.ok_or_else(|| {
        SaqrError::forbidden(
            codes::DEVICE_UNKNOWN,
            "this computer is not paired with your account",
        )
    })?;
    check_admission(&device)?;
    check_desktop_peer(&device)?;
    if device.account_subject.as_deref() != Some(owner) {
        return Err(SaqrError::forbidden(
            codes::PEER_OWNER_MISMATCH,
            "this computer does not belong to your signed-in account",
        ));
    }
    Ok(device)
}

fn write_peer_route(conn: &Connection, device_id: &str, route: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE devices SET peer_route = ?2 WHERE device_id = ?1",
        params![device_id, route],
    )?;
    Ok(())
}

fn validate_peer_route(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || !(trimmed.starts_with("ws://") || trimmed.starts_with("wss://"))
    {
        return Err(bad_params(
            "`peerRoute` must be a `ws://` or `wss://` URL (max 256 chars)",
        ));
    }
    Ok(trimmed.to_owned())
}

/// The relay `allowlist.sync` control message for the current registry.
fn allowlist_sync(conn: &Connection, generation: u64) -> Result<Value> {
    let mut stmt = conn.prepare("SELECT device_id, jkt FROM devices WHERE status = 'active' AND repair_required = 0 ORDER BY device_id")?;
    let rows = stmt.query_map([], |r| {
        Ok(json!({"deviceId": r.get::<_, String>(0)?, "jkt": r.get::<_, String>(1)?}))
    })?;
    let devices: Vec<Value> = rows.collect::<rusqlite::Result<_>>()?;
    Ok(json!({"t": "allowlist.sync", "generation": generation, "devices": devices}))
}

fn identity_from_secrets(host_id: &str, secrets: &[u8]) -> Result<HostIdentity> {
    if secrets.len() != 64 {
        return Err(SaqrError::internal(
            "stored host identity has the wrong length",
        ));
    }
    let mut seed = Zeroizing::new([0u8; 32]);
    let mut noise = Zeroizing::new([0u8; 32]);
    seed.copy_from_slice(&secrets[..32]);
    noise.copy_from_slice(&secrets[32..]);
    Ok(HostIdentity::from_secrets(host_id, &seed, &noise))
}

fn store_identity(
    conn: &Connection,
    root: &RootKey,
    id: &HostIdentity,
    epoch: u64,
    now: u64,
) -> Result<()> {
    let (seed, noise) = id.secret_parts();
    let mut both = Zeroizing::new(Vec::with_capacity(64));
    both.extend_from_slice(seed.as_slice());
    both.extend_from_slice(noise.as_slice());
    let wrapped = root.wrap(&ctx_identity(id.host_id(), epoch), &both)?;
    conn.execute(
        "INSERT INTO host_identity (id, host_id, signing_public, noise_public, wrapped_secrets, identity_epoch, created_at)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (id) DO UPDATE SET host_id = excluded.host_id, signing_public = excluded.signing_public,
           noise_public = excluded.noise_public, wrapped_secrets = excluded.wrapped_secrets,
           identity_epoch = excluded.identity_epoch, created_at = excluded.created_at",
        params![id.host_id(), b64url(&id.signing_public()), b64url(&id.noise_public()), wrapped, i64_of(epoch), i64_of(now)],
    )?;
    Ok(())
}

#[cfg(unix)]
fn restrict_dir(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn restrict_dir(_path: &std::path::Path) {}

/// A test config whose root key lives in a fresh in-memory store (never the OS keychain).
/// Clone it to reopen the same host.
#[cfg(test)]
fn test_config(dir: impl Into<PathBuf>) -> SaqrConfig {
    let mut cfg = SaqrConfig::new(dir);
    cfg.root_key = Some(Arc::new(crate::root_key::MemoryRootKeyStore::default()));
    cfg
}

#[cfg(test)]
mod digest_tests {
    use super::request_digest;
    use serde_json::json;

    #[test]
    fn request_digest_ignores_key_order_but_not_values() {
        let a = request_digest(
            "orc.prompt",
            &json!({"text": "hi", "opts": {"a": 1, "b": [1, 2]}}),
        );
        let b = request_digest(
            "orc.prompt",
            &json!({"opts": {"b": [1, 2], "a": 1}, "text": "hi"}),
        );
        assert_eq!(a, b);
        assert_ne!(
            a,
            request_digest(
                "orc.prompt",
                &json!({"text": "hi", "opts": {"a": 1, "b": [2, 1]}})
            )
        );
        assert_ne!(
            a,
            request_digest(
                "orc.steer",
                &json!({"text": "hi", "opts": {"a": 1, "b": [1, 2]}})
            )
        );
        assert_ne!(
            request_digest("m", &json!(null)),
            request_digest("m", &json!({}))
        );
    }
}

#[cfg(test)]
mod storage_failure_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::client::{open_session, PairingClient};
    use crate::keys::{DeviceKeys, HostKeyBundle};
    use crate::null_sink;
    use crate::qr::PairingQr;

    fn pair_and_open_session(host: &Saqr) -> DeviceKeys {
        let now = host.now();
        let phone = DeviceKeys::generate();
        let started = host.call("device.pair.start", json!({})).unwrap();
        let qr = PairingQr::parse(started["uri"].as_str().unwrap(), now).unwrap();
        let bundle: HostKeyBundle = serde_json::from_value(started["bundle"].clone()).unwrap();
        let client = PairingClient::new(&phone, qr, &bundle, "Test Phone", "ios").unwrap();
        let (m1, init) = client.request(now).unwrap();
        let req = host
            .call("remote.pair.handshake", json!({"message": b64url(&m1)}))
            .unwrap();
        let reply = PairingClient::read_response(
            init,
            &b64url_decode(req["message"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(reply["t"], "pair.pending");
        host.call(
            "device.pair.approve",
            json!({"requestId": req["requestId"], "sas": client.sas()}),
        )
        .unwrap();
        let noise: [u8; 32] = b64url_decode(&bundle.noise_key)
            .unwrap()
            .try_into()
            .unwrap();
        let (s1, pending) = open_session(&phone, &bundle.host_id, noise, now, None).unwrap();
        let opened = host
            .call("remote.session.open", json!({"message": b64url(&s1)}))
            .unwrap();
        pending
            .finish(&b64url_decode(opened["message"].as_str().unwrap()).unwrap())
            .unwrap();
        phone
    }

    /// Review of #580 (round 4): the LAN gateway lets anyone who reaches its port send an op-2
    /// packet, and each one is counted against the host's one pairing budget before a byte of it
    /// is read. A command that can reach the port spends the budget with garbage, and a person
    /// pairing their phone is refused until it stops.
    #[test]
    fn rev580r4_packets_without_an_invitation_do_not_spend_the_pairing_budget() {
        let dir = tempfile::tempdir().unwrap();
        let host = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
        for _ in 0..40 {
            let _ = host.call(
                "remote.pair.handshake",
                json!({"message": b64url(&[0u8; 8])}),
            );
        }
        pair_and_open_session(&host);
    }

    /// The same for session opens: after a phone is paired, op-3 garbage spends the budget of
    /// session opens and the paired phone can no longer connect.
    #[test]
    fn rev580r4_packets_without_a_paired_key_do_not_spend_the_session_budget() {
        let dir = tempfile::tempdir().unwrap();
        let host = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
        let phone = pair_and_open_session(&host);
        for _ in 0..130 {
            let _ = host.call("remote.session.open", json!({"message": b64url(&[0u8; 8])}));
        }
        let bundle: HostKeyBundle =
            serde_json::from_value(host.call("saqr.host.bundle", json!({})).unwrap()).unwrap();
        let noise: [u8; 32] = b64url_decode(&bundle.noise_key)
            .unwrap()
            .try_into()
            .unwrap();
        let (s1, _pending) =
            open_session(&phone, &bundle.host_id, noise, host.now(), None).unwrap();
        let opened = host.call("remote.session.open", json!({"message": b64url(&s1)}));
        assert!(
            opened.is_ok(),
            "the paired phone was refused after garbage packets: {:?}",
            opened.err().map(|e| e.code)
        );
    }

    #[test]
    fn rejected_route_configure_batch_leaves_previous_routes_intact() {
        let dir = tempfile::tempdir().unwrap();
        let host = Saqr::open(test_config(dir.path()), null_sink()).unwrap();
        let routes = || host.call("remote.status", json!({})).unwrap()["routes"].clone();

        let initial = routes();
        let err = host
            .call(
                "remote.route.select",
                json!({
                    "configure": [
                        {"kind": "relay", "address": "fixture.invalid"},
                        {"kind": "lan", "address": ""}
                    ]
                }),
            )
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(routes(), initial);

        host.call(
            "remote.route.select",
            json!({
                "configure": [{"kind": "lan", "address": "192.168.1.5:7443"}],
                "reports": [{"kind": "lan", "healthy": true, "latencyMs": 3}]
            }),
        )
        .unwrap();
        let _phone = pair_and_open_session(&host);
        let status_before = host.call("remote.status", json!({})).unwrap();
        let established = status_before["routes"].clone();
        assert_eq!(status_before["sessions"], 1);

        let err = host
            .call(
                "remote.route.select",
                json!({
                    "configure": [
                        {"kind": "relay", "address": "wss://relay.invalid"},
                        {"kind": "tunnel", "address": "x".repeat(257)}
                    ]
                }),
            )
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(routes(), established);

        let err = host
            .call(
                "remote.route.select",
                json!({
                    "configure": [{"kind": "relay", "address": "wss://relay.invalid"}],
                    "reports": [{"kind": "tunnel", "healthy": true}]
                }),
            )
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert_eq!(routes(), established);

        let err = host
            .call(
                "remote.route.select",
                json!({
                    "configure": [{"kind": "relay", "address": "wss://relay.invalid"}],
                    "pin": "tunnel"
                }),
            )
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        let status_after = host.call("remote.status", json!({})).unwrap();
        assert_eq!(status_after["routes"], established);
        assert_eq!(status_after["activeRoute"], status_before["activeRoute"]);
        assert_eq!(
            status_after["routeGeneration"],
            status_before["routeGeneration"]
        );
        assert_eq!(status_after["sessions"], 1);
    }

    #[test]
    fn route_select_outbox_failure_leaves_routes_and_sessions_intact_until_retry() {
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::<SaqrEvent>::new()));
        let sink_events = events.clone();
        let host = Saqr::open(
            test_config(dir.path()),
            Arc::new(move |ev| {
                sink_events.lock().unwrap().push(ev.clone());
                Ok(())
            }),
        )
        .unwrap();

        host.call(
            "remote.route.select",
            json!({
                "configure": [
                    {"kind": "lan", "address": "192.168.1.5:7443"},
                    {"kind": "relay", "address": "wss://relay.invalid"}
                ],
                "reports": [
                    {"kind": "lan", "healthy": true, "latencyMs": 2},
                    {"kind": "relay", "healthy": true, "latencyMs": 15}
                ]
            }),
        )
        .unwrap();
        let _phone = pair_and_open_session(&host);
        let before = host.call("remote.status", json!({})).unwrap();
        assert_eq!(before["activeRoute"], "lan");
        assert_eq!(before["routeGeneration"], 1);
        assert_eq!(before["sessions"], 1);
        events.lock().unwrap().clear();

        // Inject a SQLite outbox insert failure for `REMOTE.ROUTE.SELECTED`.
        host.db()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_route_selected \
                 BEFORE INSERT ON outbox \
                 WHEN NEW.event_type = 'REMOTE.ROUTE.SELECTED' \
                 BEGIN SELECT RAISE(ABORT, 'injected outbox failure'); END;",
            )
            .unwrap();

        let err = host
            .call(
                "remote.route.select",
                json!({"reports": [{"kind": "lan", "healthy": false}]}),
            )
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Internal);

        // Live routes, generation, and sessions must remain untouched when persistence fails.
        let during = host.call("remote.status", json!({})).unwrap();
        assert_eq!(during["routes"], before["routes"]);
        assert_eq!(during["activeRoute"], "lan");
        assert_eq!(during["routeGeneration"], 1);
        assert_eq!(during["sessions"], 1);
        assert!(events.lock().unwrap().is_empty());

        // Clear the injected failure and retry: the switch commits and emits cleanly.
        host.db()
            .unwrap()
            .execute_batch("DROP TRIGGER fail_route_selected;")
            .unwrap();

        let retried = host
            .call(
                "remote.route.select",
                json!({"reports": [{"kind": "lan", "healthy": false}]}),
            )
            .unwrap();
        assert_eq!(retried["selected"]["kind"], "relay");
        assert_eq!(retried["selected"]["generation"], 2);
        assert_eq!(retried["selected"]["switchedFrom"], "lan");
        assert_eq!(retried["sessionsClosed"], 1);

        let after = host.call("remote.status", json!({})).unwrap();
        assert_eq!(after["activeRoute"], "relay");
        assert_eq!(after["routeGeneration"], 2);
        assert_eq!(after["sessions"], 0);

        let delivered = events.lock().unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].event_type, "REMOTE.ROUTE.SELECTED");
        assert_eq!(
            delivered[0].payload,
            json!({"kind": "relay", "generation": 2, "from": "lan"})
        );
    }

    #[test]
    fn route_unavailable_commits_route_loss_fences_sessions_and_recovers_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::<SaqrEvent>::new()));
        let sink_events = events.clone();
        let host = Saqr::open(
            test_config(dir.path()),
            Arc::new(move |ev| {
                sink_events.lock().unwrap().push(ev.clone());
                Ok(())
            }),
        )
        .unwrap();

        host.call(
            "remote.route.select",
            json!({
                "configure": [{"kind": "lan", "address": "192.168.1.5:7443"}],
                "reports": [{"kind": "lan", "healthy": true, "latencyMs": 3}]
            }),
        )
        .unwrap();
        let _phone = pair_and_open_session(&host);
        events.lock().unwrap().clear();

        // Reporting the sole active route unhealthy returns ROUTE_UNAVAILABLE while committing
        // the route loss, advancing the generation fence, and closing live sessions.
        let err = host
            .call(
                "remote.route.select",
                json!({"reports": [{"kind": "lan", "healthy": false}]}),
            )
            .unwrap_err();
        assert_eq!(err.code, codes::ROUTE_UNAVAILABLE);
        assert_eq!(err.kind, ErrorKind::Conflict);

        let lost = host.call("remote.status", json!({})).unwrap();
        assert!(lost["activeRoute"].is_null());
        assert_eq!(lost["routeGeneration"], 2);
        assert_eq!(lost["sessions"], 0);
        assert_eq!(lost["routes"][0]["healthy"], false);
        assert!(events.lock().unwrap().is_empty());

        // When the route recovers, selection advances generation again and emits SELECTED.
        let recovered = host
            .call(
                "remote.route.select",
                json!({"reports": [{"kind": "lan", "healthy": true, "latencyMs": 4}]}),
            )
            .unwrap();
        assert_eq!(recovered["selected"]["kind"], "lan");
        assert_eq!(recovered["selected"]["generation"], 3);
        assert!(recovered["selected"]["switchedFrom"].is_null());

        let delivered = events.lock().unwrap();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].event_type, "REMOTE.ROUTE.SELECTED");
        assert_eq!(
            delivered[0].payload,
            json!({"kind": "lan", "generation": 3, "from": null})
        );
    }
}
