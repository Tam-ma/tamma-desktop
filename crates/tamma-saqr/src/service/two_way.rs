//! Two-way computer pairing (issue #288).
//!
//! Computer-to-computer pairing (#127) used to go one way: the joining computer (A) kept its own
//! device keys and an envelope secret, the approving computer (B) kept A's device keys, and
//! neither could open a Noise IK session to the other after a restart.
//!
//! Now both sides write the same symmetric row for the pair, keyed by the pair's one device id:
//!
//! | Columns | Meaning |
//! |---|---|
//! | `jkt`, `signing_public`, `noise_public` | The other computer's device key for this pair: the key it opens sessions and relay connections to this computer with |
//! | `remote_host_id`, `remote_signing_public`, `remote_noise_public` | Pins of the other computer's host keys, used to open sessions to it |
//! | `brain_device_id` | The other computer's Tamma device id, as it said in the authenticated exchange |
//! | `peer_relay_handle` | The other computer's relay mailbox (thumbprint of its pinned signing key) |
//! | `peer_relay_key`, `local_noise_key` | This computer's own device keys for the pair, wrapped under the root key |
//! | `envelope_keys` | The pair's shared envelope secret, wrapped |
//!
//! **The completion exchange** runs inside the first Noise IK session A opens to B, after B
//! approved A's device with the SAS:
//!
//! 1. A puts its offer in message 1 (`reciprocal`): its signed host key bundle, its account
//!    subject and its Tamma device id. Message 1 is authenticated by A's device key, the key B
//!    pinned when the person confirmed the SAS on both screens, and carries a fresh DPoP proof.
//! 2. B checks the offer against the pairing: same signed-in account, a valid bundle for the
//!    host id A named when it asked to pair, and still inside the pairing window. B mints its
//!    own device keys for the pair, pins A's host keys and answers in message 2 with the public
//!    half. Message 2 is authenticated by B's host key, which A pinned from the pairing link.
//! 3. A checks the answer (same account, same host, same device id) and writes its row.
//!
//! Nothing secret crosses the wire in the exchange: each side's private keys are minted and kept
//! on that side. Every check fails closed, and a second offer with other keys is refused.

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::{
    check_desktop_peer, ctx_envelope, ctx_peer_relay, emit, i64_of, load_device,
    load_same_user_peer, meta_bump, sealed, validate_peer_route, DeviceRow, Saqr, DEVICE_COLUMNS,
};
use crate::client::{open_session, PendingSession, SessionClient};
use crate::dpop::jwk_thumbprint;
use crate::error::{codes, Result, SaqrError};
use crate::keys::{DeviceKeys, HostKeyBundle, VerifiedHostKeys};
use crate::util::{
    b64url, b64url_array, b64url_decode, bad_params, fingerprint, is_handle, random_bytes,
};

/// Version of the two-way completion exchange.
const EXCHANGE_V: u64 = 1;

/// Domain separation for the offer's host-key proof of possession.
const OFFER_PROOF_CONTEXT: &[u8] = b"tamma-saqr/two-way-offer/v1\0";

/// The bytes the joining computer signs with its host key in the offer: the approving
/// computer's host id and the SAS-approved device key, each length-prefixed. The proof shows
/// the host key's holder made this offer for this pairing, so the bundle is never taken on
/// trust alone and an offer can't be replayed into another pairing.
fn offer_proof_message(
    remote_host_id: &str,
    device_id: &str,
    device_jkt: &str,
    device_noise_fingerprint: &str,
) -> Vec<u8> {
    let mut m = OFFER_PROOF_CONTEXT.to_vec();
    for field in [
        remote_host_id,
        device_id,
        device_jkt,
        device_noise_fingerprint,
    ] {
        m.extend_from_slice(&u16::try_from(field.len()).unwrap_or(u16::MAX).to_be_bytes());
        m.extend_from_slice(field.as_bytes());
    }
    m
}

fn verify_offer_proof(signing: &[u8; 32], message: &[u8], proof: Option<&str>) -> Result<()> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let bad = || key_mismatch("the offer's host-key proof does not verify");
    let sig: [u8; 64] = proof.and_then(b64url_array).ok_or_else(bad)?;
    VerifyingKey::from_bytes(signing)
        .map_err(|_| bad())?
        .verify(message, &Signature::from_bytes(&sig))
        .map_err(|_| bad())
}

pub(super) fn ctx_peer_noise(device_id: &str) -> String {
    format!("peer-noise-key\0{device_id}")
}

/// Parameters for writing a paired computer's row on the computer that joined (issue #288).
///
/// Built from the first session the joining computer opened with
/// [`crate::client::open_pairing_session`]; the other computer's answer is read from that
/// session's grant.
#[derive(Clone, Copy)]
pub struct OutboundDesktopPeer<'a> {
    /// This computer's device keys for the pair. Their device id is the pair's id on both sides.
    pub local_keys: &'a DeviceKeys,
    pub label: &'a str,
    pub platform: &'a str,
    /// The other computer's host keys, verified against the pairing link's pins.
    pub remote_host_keys: VerifiedHostKeys,
    pub peer_route: &'a str,
    /// The first session, opened with [`crate::client::open_pairing_session`].
    pub session: &'a SessionClient,
}

impl std::fmt::Debug for OutboundDesktopPeer<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboundDesktopPeer")
            .field("device_id", &self.local_keys.device_id)
            .field("label", &self.label)
            .field("platform", &self.platform)
            .field("remote_host_id", &self.session.host_id)
            .field("peer_route", &self.peer_route)
            .field("generation", &self.session.generation)
            .finish_non_exhaustive()
    }
}

/// The two-way columns of one device row.
#[derive(Default)]
struct PeerPins {
    remote_signing_public: Option<String>,
    remote_noise_public: Option<String>,
    relay_key: Option<Vec<u8>>,
    noise_key: Option<Vec<u8>>,
}

fn load_pins(conn: &Connection, device_id: &str) -> Result<PeerPins> {
    Ok(conn
        .query_row(
            "SELECT remote_signing_public, remote_noise_public, peer_relay_key, local_noise_key FROM devices WHERE device_id = ?1",
            [device_id],
            |r| {
                Ok(PeerPins {
                    remote_signing_public: r.get(0)?,
                    remote_noise_public: r.get(1)?,
                    relay_key: r.get(2)?,
                    noise_key: r.get(3)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

fn key_mismatch(message: &'static str) -> SaqrError {
    SaqrError::unauthenticated(codes::PAIRING_KEY_MISMATCH, message)
}

fn owner_mismatch() -> SaqrError {
    SaqrError::forbidden(
        codes::PEER_OWNER_MISMATCH,
        "the other computer is signed in to a different account",
    )
}

fn repair_required() -> SaqrError {
    SaqrError::forbidden(
        codes::DEVICE_REPAIR_REQUIRED,
        "this computer was paired one way only; pair the two computers again",
    )
}

/// An optional Tamma device id from the exchange: absent, or a well-formed handle.
fn brain_device_id(v: &Value) -> Result<Option<String>> {
    match v.get("brainDeviceId") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if is_handle(s, 4, 128) => Ok(Some(s.clone())),
        Some(_) => Err(bad_params("`brainDeviceId` is malformed")),
    }
}

/// `accountSubject` in the exchange must equal this computer's signed-in account.
fn same_account(v: &Value, owner: &str) -> Result<()> {
    if v.get("accountSubject").and_then(Value::as_str) == Some(owner) {
        Ok(())
    } else {
        Err(owner_mismatch())
    }
}

fn exchange_version(v: &Value) -> Result<()> {
    if v.get("v").and_then(Value::as_u64) == Some(EXCHANGE_V) {
        Ok(())
    } else {
        Err(bad_params("unsupported two-way pairing exchange"))
    }
}

/// Verifies a host key bundle's own signature and that it names `host_id`.
fn verify_bundle(raw: Option<&Value>, host_id: &str) -> Result<VerifiedHostKeys> {
    let invalid =
        || SaqrError::unauthenticated(codes::BUNDLE_INVALID, "host key bundle failed verification");
    let bundle: HostKeyBundle = raw
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(invalid)?;
    if bundle.host_id != host_id {
        return Err(key_mismatch(
            "the offer names another computer than the one that paired",
        ));
    }
    let signing: [u8; 32] = b64url_array(&bundle.signing_key).ok_or_else(invalid)?;
    let noise: [u8; 32] = b64url_array(&bundle.noise_key).ok_or_else(invalid)?;
    bundle.verify(host_id, &fingerprint(&signing), &fingerprint(&noise))
}

fn decode_key(raw: Option<&str>) -> Result<[u8; 32]> {
    raw.and_then(b64url_array)
        .ok_or_else(|| SaqrError::internal("a pinned peer key is malformed"))
}

impl Saqr {
    /// This computer's Tamma device id (`dev-…`), when known.
    fn local_brain_device_id(&self) -> Option<String> {
        let read = self.local_device.read().ok().and_then(|r| r.clone());
        read.and_then(|read| read())
            .filter(|id| is_handle(id, 4, 128))
    }

    /// This computer's half of the two-way completion exchange, sent by the joining computer
    /// in its first session to `remote_host_id` with `device` (see
    /// [`crate::client::open_pairing_session`]). Public data only: the signed host key bundle,
    /// the account subject, the Tamma device id, and a proof signed by this computer's host key
    /// over the other computer's host id and `device`'s public keys.
    pub fn peer_pairing_offer(&self, remote_host_id: &str, device: &DeviceKeys) -> Result<Value> {
        let Some(owner) = self.owner_subject() else {
            return Err(SaqrError::unauthenticated(
                codes::SIGN_IN_REQUIRED,
                "sign in before pairing another computer",
            ));
        };
        let message = offer_proof_message(
            remote_host_id,
            &device.device_id,
            &device.jkt(),
            &device.noise_fingerprint(),
        );
        let (bundle, proof) = self.with_identity(|i| (json!(i.bundle()), i.sign(&message)))?;
        Ok(json!({
            "v": EXCHANGE_V,
            "hostBundle": bundle,
            "proof": b64url(&proof),
            "accountSubject": owner,
            "brainDeviceId": self.local_brain_device_id(),
        }))
    }

    /// Refuses keys or a host id that are this computer's own: a computer never pairs with
    /// itself, which would let its own frames pass the `header.host_id` reflection check.
    fn refuse_own_identity(&self, host_id: &str, keys: &[[u8; 32]]) -> Result<()> {
        let (own_id, own_signing, own_noise) =
            self.with_identity(|i| (i.host_id().to_owned(), i.signing_public(), i.noise_public()))?;
        if host_id == own_id || keys.iter().any(|k| *k == own_signing || *k == own_noise) {
            return Err(key_mismatch("a computer can't pair with itself"));
        }
        Ok(())
    }

    /// The approving computer's side of the exchange, run inside `session_open` under the
    /// database lock once the device key, admission and DPoP proof have passed. Pins the
    /// joining computer's host keys, mints this computer's device keys for the pair, and
    /// returns their public half for the grant. A repeat of the same offer (a retried
    /// completion) gets the same answer; any other offer is refused.
    pub(super) fn accept_reciprocal(
        &self,
        conn: &Connection,
        device: &DeviceRow,
        offer: &Value,
        now: u64,
    ) -> Result<Value> {
        check_desktop_peer(device)?;
        let Some(owner) = self.owner_subject() else {
            return Err(SaqrError::unauthenticated(
                codes::SIGN_IN_REQUIRED,
                "sign in before pairing another computer",
            ));
        };
        if device.account_subject.as_deref() != Some(owner.as_str()) {
            return Err(owner_mismatch());
        }
        exchange_version(offer)?;
        same_account(offer, &owner)?;
        let remote_host_id = device
            .remote_host_id
            .as_deref()
            .ok_or_else(owner_mismatch)?;
        let remote = verify_bundle(offer.get("hostBundle"), remote_host_id)?;
        self.refuse_own_identity(remote_host_id, &[remote.signing, remote.noise])?;
        // The host key's holder made this offer, for this pairing: this computer's host id and
        // the device key the person approved with the SAS.
        let device_noise: [u8; 32] = b64url_array(&device.noise_public)
            .ok_or_else(|| SaqrError::internal("a paired device key is malformed"))?;
        verify_offer_proof(
            &remote.signing,
            &offer_proof_message(
                &self.host_id()?,
                &device.device_id,
                &device.jkt,
                &fingerprint(&device_noise),
            ),
            offer.get("proof").and_then(Value::as_str),
        )?;
        let remote_brain = brain_device_id(offer)?;
        let signing_b64 = b64url(&remote.signing);
        let noise_b64 = b64url(&remote.noise);
        let pins = load_pins(conn, &device.device_id)?;
        let keys = match (&pins.remote_signing_public, &pins.remote_noise_public) {
            (Some(signing), Some(noise)) => {
                if *signing != signing_b64 || *noise != noise_b64 {
                    return Err(key_mismatch(
                        "the other computer's keys differ from the ones pinned at pairing",
                    ));
                }
                self.local_peer_keys(&device.device_id, &pins)?
            }
            _ => {
                if now > device.approved_at.saturating_add(self.cfg.pairing_ttl_ms) {
                    return Err(SaqrError::expired(
                        codes::INVITATION_EXPIRED,
                        "the pairing finished too long ago; pair the two computers again",
                    ));
                }
                let seed = Zeroizing::new(random_bytes::<32>());
                let noise = Zeroizing::new(random_bytes::<32>());
                let keys = DeviceKeys::from_seeds(&device.device_id, &seed, &noise);
                self.write_two_way(
                    conn,
                    &device.device_id,
                    &keys,
                    &remote,
                    remote_brain.as_deref(),
                )?;
                keys
            }
        };
        Ok(json!({
            "v": EXCHANGE_V,
            "hostId": self.host_id()?,
            "deviceId": device.device_id,
            "accountSubject": owner,
            "brainDeviceId": self.local_brain_device_id(),
            "jwk": {"kty": "OKP", "crv": "Ed25519", "x": b64url(&keys.signing_public())},
            "noisePublic": b64url(&keys.noise_public()),
        }))
    }

    /// Writes the two-way columns: the other computer's host pins and mailbox, and this
    /// computer's own device keys for the pair (wrapped).
    fn write_two_way(
        &self,
        conn: &Connection,
        device_id: &str,
        local: &DeviceKeys,
        remote: &VerifiedHostKeys,
        remote_brain: Option<&str>,
    ) -> Result<()> {
        let seed = local.signing_seed();
        let noise = Zeroizing::new(local.noise_secret().to_bytes());
        let relay_key = self
            .root
            .wrap(&ctx_peer_relay(device_id), seed.as_slice())?;
        let noise_key = self
            .root
            .wrap(&ctx_peer_noise(device_id), noise.as_slice())?;
        conn.execute(
            "UPDATE devices SET remote_signing_public = ?2, remote_noise_public = ?3, brain_device_id = ?4,
               peer_relay_handle = ?5, peer_relay_key = ?6, local_noise_key = ?7 WHERE device_id = ?1",
            params![
                device_id,
                b64url(&remote.signing),
                b64url(&remote.noise),
                remote_brain,
                jwk_thumbprint(&remote.signing),
                relay_key,
                noise_key,
            ],
        )?;
        Ok(())
    }

    /// This computer's device keys for the pair, unwrapped. Rows paired one way only (no Noise
    /// key) need pairing again.
    fn local_peer_keys(&self, device_id: &str, pins: &PeerPins) -> Result<DeviceKeys> {
        let (Some(relay_key), Some(noise_key)) = (&pins.relay_key, &pins.noise_key) else {
            return Err(repair_required());
        };
        let as_key = |plain: Zeroizing<Vec<u8>>| -> Result<Zeroizing<[u8; 32]>> {
            let arr: [u8; 32] = plain
                .as_slice()
                .try_into()
                .map_err(|_| SaqrError::internal("a peer device key has the wrong length"))?;
            Ok(Zeroizing::new(arr))
        };
        let seed = as_key(self.root.unwrap(&ctx_peer_relay(device_id), relay_key)?)?;
        let noise = as_key(self.root.unwrap(&ctx_peer_noise(device_id), noise_key)?)?;
        Ok(DeviceKeys::from_seeds(device_id, &seed, &noise))
    }

    /// Writes a paired computer's row on the computer that joined, once the other computer
    /// approved it with the SAS and answered the two-way exchange in the first session's grant.
    ///
    /// Trust comes from the signed-in account (`owner_subject`, which must match the other
    /// computer's on both sides), the 4-character SAS confirmed on both screens, the host keys
    /// pinned by the pairing link, and Desktop-session gating in `tammad`. Fails closed on any
    /// mismatch, and on an answer missing (the other computer predates two-way pairing).
    pub fn register_outbound_desktop_peer(&self, peer: &OutboundDesktopPeer<'_>) -> Result<Value> {
        let Some(local_owner) = self.owner_subject() else {
            return Err(SaqrError::unauthenticated(
                codes::SIGN_IN_REQUIRED,
                "sign in before pairing another computer",
            ));
        };
        let session = peer.session;
        let device_id = peer.local_keys.device_id.as_str();
        let remote_host_id = session.host_id.as_str();
        if !is_handle(device_id, 8, 128) || !is_handle(remote_host_id, 4, 128) {
            return Err(bad_params("desktop peer identifiers are malformed"));
        }
        if session.device_id != device_id {
            return Err(key_mismatch("the session belongs to another device"));
        }
        let label = super::clean_label(peer.label)?;
        let platform = super::clean_platform(peer.platform)?;
        let route = validate_peer_route(peer.peer_route)?;

        // The other computer's half of the exchange.
        let answer = session.reciprocal().ok_or_else(|| {
            SaqrError::forbidden(
                codes::DEVICE_REPAIR_REQUIRED,
                "the other computer can't pair both ways yet; update Tamma on it and pair again",
            )
        })?;
        exchange_version(answer)?;
        same_account(answer, &local_owner)?;
        if answer.get("hostId").and_then(Value::as_str) != Some(remote_host_id) {
            return Err(key_mismatch("the answer comes from another computer"));
        }
        if answer.get("deviceId").and_then(Value::as_str) != Some(device_id) {
            return Err(key_mismatch("the answer names another pairing"));
        }
        let reverse_signing: [u8; 32] = answer["jwk"]["x"]
            .as_str()
            .filter(|_| answer["jwk"]["kty"] == "OKP" && answer["jwk"]["crv"] == "Ed25519")
            .and_then(b64url_array)
            .ok_or_else(|| bad_params("`jwk` must be an Ed25519 public JWK"))?;
        let reverse_noise: [u8; 32] = answer
            .get("noisePublic")
            .and_then(Value::as_str)
            .and_then(b64url_array)
            .ok_or_else(|| bad_params("`noisePublic` must be a 32-byte key"))?;
        if reverse_noise == peer.local_keys.noise_public()
            || reverse_signing == peer.local_keys.signing_public()
        {
            return Err(key_mismatch("the answer echoes this computer's own keys"));
        }
        self.refuse_own_identity(
            remote_host_id,
            &[
                peer.remote_host_keys.signing,
                peer.remote_host_keys.noise,
                reverse_signing,
                reverse_noise,
            ],
        )?;
        let remote_brain = brain_device_id(answer)?;
        let reverse_jkt = jwk_thumbprint(&reverse_signing);

        let now = self.now();
        let generation = session.generation;
        let envelope_epoch = u64::from(session.envelope_epoch);
        if generation < 1 || envelope_epoch < 1 {
            return Err(bad_params(
                "the session grant has no valid generation or envelope epoch",
            ));
        }
        let mut conn = self.db()?;
        let tx = conn.transaction()?;
        // A retried completion may find its own row. It must be the same active computer
        // pairing with the same keys: a phone, a revoked row or other keys are never
        // overwritten or brought back here.
        if let Some(existing) = load_device(&tx, device_id)? {
            if existing.device_kind != "desktop" || existing.status != "active" {
                return Err(SaqrError::conflict(
                    codes::ALREADY_PAIRED,
                    "this pairing id already belongs to another device on this computer",
                ));
            }
            if existing.remote_host_id.as_deref() != Some(remote_host_id)
                || existing.signing_public != b64url(&reverse_signing)
                || existing.noise_public != b64url(&reverse_noise)
            {
                return Err(key_mismatch(
                    "the other computer's keys differ from the ones pinned at pairing",
                ));
            }
        }
        let pins = load_pins(&tx, device_id)?;
        if pins
            .remote_noise_public
            .as_ref()
            .is_some_and(|n| *n != b64url(&peer.remote_host_keys.noise))
            || pins
                .remote_signing_public
                .as_ref()
                .is_some_and(|s| *s != b64url(&peer.remote_host_keys.signing))
        {
            return Err(key_mismatch(
                "the other computer's keys differ from the ones pinned at pairing",
            ));
        }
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
                device_id,
                label,
                platform,
                reverse_jkt,
                b64url(&reverse_signing),
                b64url(&reverse_noise),
                i64_of(generation),
                i64_of(now),
                i64_of(envelope_epoch),
                remote_host_id,
                local_owner,
                route,
            ],
        )?;
        tx.execute(
            "UPDATE envelope_keys SET retire_after = ?2 WHERE device_id = ?1 AND epoch != ?3 AND retire_after IS NULL",
            params![
                device_id,
                i64_of(now + sealed::MAX_ENVELOPE_TTL_MS),
                i64_of(envelope_epoch)
            ],
        )?;
        let wrapped = self.root.wrap(
            &ctx_envelope(device_id, envelope_epoch),
            session.envelope_secret().as_slice(),
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO envelope_keys (device_id, epoch, wrapped_secret, created_at, retire_after) VALUES (?1, ?2, ?3, ?4, NULL)",
            params![device_id, i64_of(envelope_epoch), wrapped, i64_of(now)],
        )?;
        self.write_two_way(
            &tx,
            device_id,
            peer.local_keys,
            &peer.remote_host_keys,
            remote_brain.as_deref(),
        )?;
        // This computer's registry now admits the other computer's device key: its relay
        // mailbox must learn it.
        let allowlist_generation = meta_bump(&tx, "allowlist_generation")?;
        emit(
            &tx,
            "DEVICE.PAIRING.APPROVED",
            json!({
                "device_id": device_id,
                "status": "active",
                "label": label,
                "platform": platform,
                "deviceKind": "desktop",
                "jkt": reverse_jkt,
                "noiseFingerprint": fingerprint(&reverse_noise),
                "generation": generation,
                "approvedAt": now,
            }),
            Some(device_id),
        )?;
        tx.commit()?;
        drop(conn);
        let _ = self.flush();
        Ok(json!({
            "deviceId": device_id,
            "label": label,
            "platform": platform,
            "deviceKind": "desktop",
            "remoteHostId": remote_host_id,
            "peerRoute": route,
            "generation": generation,
            "envelopeEpoch": envelope_epoch,
            "allowlistGeneration": allowlist_generation,
            "twoWay": true,
            "status": "active",
        }))
    }

    /// Opens a fresh Noise IK session to a paired computer from the keys this computer keeps
    /// for the pair: its own device keys (unwrapped) and the other computer's pinned host Noise
    /// key. Works on either side of a two-way pairing and after a restart. Rows paired one way
    /// only are refused with `DEVICE.REPAIR_REQUIRED`.
    pub fn open_peer_session(
        &self,
        device_id: &str,
        expected_owner_subject: Option<&str>,
        resume: Option<(&str, u64)>,
    ) -> Result<(Vec<u8>, PendingSession)> {
        let (device, keys, remote_noise) = {
            let conn = self.db()?;
            let device = load_same_user_peer(&conn, device_id, expected_owner_subject)?;
            let pins = load_pins(&conn, device_id)?;
            if pins.remote_signing_public.is_none() {
                return Err(repair_required());
            }
            let Some(remote_noise) = pins.remote_noise_public.as_deref() else {
                return Err(repair_required());
            };
            let remote_noise = decode_key(Some(remote_noise))?;
            let keys = self.local_peer_keys(device_id, &pins)?;
            (device, keys, remote_noise)
        };
        let host_id = device
            .remote_host_id
            .as_deref()
            .ok_or_else(repair_required)?;
        open_session(&keys, host_id, remote_noise, self.now(), resume)
    }

    /// Whether `device_id` has the full two-way row: the other computer's host pins and this
    /// computer's own device keys for the pair.
    pub fn peer_is_two_way(&self, device_id: &str) -> Result<bool> {
        let conn = self.db()?;
        let Some(device) = load_device(&conn, device_id)? else {
            return Ok(false);
        };
        if device.status != "active"
            || device.repair_required
            || device.device_kind != "desktop"
            || device.remote_host_id.is_none()
        {
            return Ok(false);
        }
        let pins = load_pins(&conn, device_id)?;
        let is_key = |k: &Option<String>| {
            k.as_deref()
                .and_then(b64url_decode)
                .is_some_and(|k| k.len() == 32)
        };
        Ok(is_key(&pins.remote_signing_public)
            && is_key(&pins.remote_noise_public)
            && pins.relay_key.is_some()
            && pins.noise_key.is_some())
    }
}
