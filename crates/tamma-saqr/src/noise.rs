//! `Noise_IK_25519_ChaChaPoly_SHA256` (Noise Protocol Framework rev. 34, §5 and §7.5).
//!
//! A small, dependency-light implementation over reviewed primitives (`x25519-dalek`,
//! `chacha20poly1305`, `sha2`/`hmac`) so the crate stays `#![forbid(unsafe_code)]`-clean. It is
//! verified for wire interoperability against the `snow` reference implementation in this
//! crate's tests (both directions, payloads and transport messages).
//!
//! ```text
//! IK:  <- s
//!      ...
//!      -> e, es, s, ss      (device → host: device static + payload, encrypted)
//!      <- e, ee, se         (host → device)
//! ```
//!
//! The prologue binds the Saqr protocol version, the host identity and the endpoint roles, so a
//! handshake replayed against another host, version or role assignment fails. Every physical
//! connection runs a fresh handshake (fresh transport keys, including after a route change);
//! transport counters are separate from durable application cursors.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

use crate::error::{codes, Result, SaqrError};
use crate::util::random_bytes;

pub const PROTOCOL_NAME: &[u8] = b"Noise_IK_25519_ChaChaPoly_SHA256";
/// Noise's hard per-message limit.
pub const MAX_MESSAGE_LEN: usize = 65_535;
pub const TAG_LEN: usize = 16;
pub const DH_LEN: usize = 32;
const HASH_LEN: usize = 32;

/// The Saqr prologue: version, host identity and endpoint roles.
pub fn prologue(host_id: &str) -> Vec<u8> {
    let mut p = Vec::with_capacity(64 + host_id.len());
    p.extend_from_slice(b"tamma-saqr/noise/v1\0");
    p.push(crate::PROTOCOL_VERSION);
    p.extend_from_slice(
        &u16::try_from(host_id.len())
            .unwrap_or(u16::MAX)
            .to_be_bytes(),
    );
    p.extend_from_slice(host_id.as_bytes());
    p.extend_from_slice(b"\0initiator=device\0responder=host");
    p
}

fn handshake_error() -> SaqrError {
    SaqrError::unauthenticated(codes::NOISE_HANDSHAKE, "the Noise handshake failed")
}

type HmacSha256 = Hmac<Sha256>;

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; HASH_LEN] {
    // HMAC accepts keys of any length; this cannot fail.
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).unwrap_or_else(|_| unreachable!());
    for p in parts {
        mac.update(p);
    }
    mac.finalize().into_bytes().into()
}

/// Noise `HKDF(chaining_key, ikm)` with two outputs.
fn hkdf2(ck: &[u8; HASH_LEN], ikm: &[u8]) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
    let temp = Zeroizing::new(hmac(ck, &[ikm]));
    let o1 = Zeroizing::new(hmac(temp.as_slice(), &[&[1u8]]));
    let o2 = Zeroizing::new(hmac(temp.as_slice(), &[o1.as_slice(), &[2u8]]));
    (o1, o2)
}

/// Noise ChaChaPoly nonce: 32 zero bits followed by the little-endian 64-bit counter.
fn nonce_bytes(n: u64) -> [u8; 12] {
    let counter = n.to_le_bytes();
    std::array::from_fn(|i| i.checked_sub(4).map_or(0, |j| counter[j]))
}

/// A Noise `CipherState`.
struct CipherState {
    k: Option<Zeroizing<[u8; 32]>>,
    n: u64,
}

impl CipherState {
    fn empty() -> Self {
        CipherState { k: None, n: 0 }
    }

    fn with_key(k: Zeroizing<[u8; 32]>) -> Self {
        CipherState { k: Some(k), n: 0 }
    }

    fn next_nonce(&mut self) -> Result<u64> {
        // 2^64-1 is reserved by the spec.
        if self.n == u64::MAX {
            return Err(SaqrError::unauthenticated(
                codes::NOISE_NONCE_EXHAUSTED,
                "transport nonce space exhausted; reconnect",
            ));
        }
        let n = self.n;
        self.n += 1;
        Ok(n)
    }

    fn encrypt(&mut self, ad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        let Some(k) = &self.k else {
            return Ok(plaintext.to_vec());
        };
        let cipher = ChaCha20Poly1305::new(k.as_slice().into());
        let n = self.next_nonce()?;
        cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes(n)),
                Payload {
                    msg: plaintext,
                    aad: ad,
                },
            )
            .map_err(|_| SaqrError::internal("noise encryption failed"))
    }

    fn decrypt(&mut self, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>> {
        let Some(k) = &self.k else {
            return Ok(ciphertext.to_vec());
        };
        let cipher = ChaCha20Poly1305::new(k.as_slice().into());
        if self.n == u64::MAX {
            return Err(SaqrError::unauthenticated(
                codes::NOISE_NONCE_EXHAUSTED,
                "transport nonce space exhausted; reconnect",
            ));
        }
        let out = cipher
            .decrypt(
                Nonce::from_slice(&nonce_bytes(self.n)),
                Payload {
                    msg: ciphertext,
                    aad: ad,
                },
            )
            .map_err(|_| {
                SaqrError::unauthenticated(
                    codes::NOISE_DECRYPT,
                    "a Noise message failed authentication",
                )
            })?;
        // The nonce only advances on success (a forged record must not desynchronize us,
        // although the session is torn down on any failure anyway).
        self.n += 1;
        Ok(out)
    }
}

/// A Noise `SymmetricState`.
struct SymmetricState {
    ck: [u8; HASH_LEN],
    h: [u8; HASH_LEN],
    cs: CipherState,
}

impl Drop for SymmetricState {
    fn drop(&mut self) {
        self.ck.zeroize();
    }
}

impl SymmetricState {
    fn initialize(prologue: &[u8]) -> Self {
        // The protocol name is exactly HASHLEN bytes, so h = name (no hashing, no padding).
        let mut h = [0u8; HASH_LEN];
        h.copy_from_slice(PROTOCOL_NAME);
        let mut ss = SymmetricState {
            ck: h,
            h,
            cs: CipherState::empty(),
        };
        ss.mix_hash(prologue);
        ss
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut hasher = Sha256::new();
        hasher.update(self.h);
        hasher.update(data);
        self.h = hasher.finalize().into();
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (ck, k) = hkdf2(&self.ck, ikm);
        self.ck = *ck;
        self.cs = CipherState::with_key(k);
    }

    fn encrypt_and_hash(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let h = self.h;
        let ct = self.cs.encrypt(&h, plaintext)?;
        self.mix_hash(&ct);
        Ok(ct)
    }

    fn decrypt_and_hash(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        let h = self.h;
        let pt = self
            .cs
            .decrypt(&h, ciphertext)
            .map_err(|_| handshake_error())?;
        self.mix_hash(ciphertext);
        Ok(pt)
    }

    fn split(&self) -> (CipherState, CipherState) {
        let (k1, k2) = hkdf2(&self.ck, &[]);
        (CipherState::with_key(k1), CipherState::with_key(k2))
    }
}

/// X25519 refusing non-contributory (low-order) results.
fn dh(secret: &StaticSecret, public: &PublicKey) -> Result<Zeroizing<[u8; 32]>> {
    let shared = secret.diffie_hellman(public);
    if !shared.was_contributory() {
        return Err(handshake_error());
    }
    Ok(Zeroizing::new(shared.to_bytes()))
}

fn fresh_ephemeral() -> StaticSecret {
    let bytes = Zeroizing::new(random_bytes::<32>());
    StaticSecret::from(*bytes)
}

fn read_key(bytes: &[u8]) -> Result<PublicKey> {
    let arr: [u8; 32] = bytes.try_into().map_err(|_| handshake_error())?;
    Ok(PublicKey::from(arr))
}

/// The device (initiator) side.
pub struct Initiator {
    ss: SymmetricState,
    s: StaticSecret,
    e: Option<StaticSecret>,
    rs: PublicKey,
}

impl std::fmt::Debug for Initiator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Initiator(<noise handshake>)")
    }
}

impl Initiator {
    /// `s`: the device static; `responder_static`: the host Noise key pinned by the QR.
    pub fn new(s: &StaticSecret, responder_static: [u8; 32], prologue: &[u8]) -> Self {
        let mut ss = SymmetricState::initialize(prologue);
        ss.mix_hash(&responder_static); // pre-message: <- s
        Initiator {
            ss,
            s: s.clone(),
            e: None,
            rs: PublicKey::from(responder_static),
        }
    }

    /// `-> e, es, s, ss` with an encrypted payload.
    pub fn write_message1(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        let e = fresh_ephemeral();
        let e_pub = PublicKey::from(&e);
        let mut out = Vec::with_capacity(DH_LEN * 2 + TAG_LEN * 2 + payload.len());
        out.extend_from_slice(e_pub.as_bytes());
        self.ss.mix_hash(e_pub.as_bytes());
        self.ss.mix_key(dh(&e, &self.rs)?.as_slice());
        let s_pub = PublicKey::from(&self.s);
        out.extend(self.ss.encrypt_and_hash(s_pub.as_bytes())?);
        self.ss.mix_key(dh(&self.s, &self.rs)?.as_slice());
        out.extend(self.ss.encrypt_and_hash(payload)?);
        if out.len() > MAX_MESSAGE_LEN {
            return Err(handshake_error());
        }
        self.e = Some(e);
        Ok(out)
    }

    /// `<- e, ee, se`; returns the responder payload and the transport.
    pub fn read_message2(mut self, message: &[u8]) -> Result<(Vec<u8>, Transport)> {
        if message.len() < DH_LEN + TAG_LEN || message.len() > MAX_MESSAGE_LEN {
            return Err(handshake_error());
        }
        let e = self.e.take().ok_or_else(handshake_error)?;
        let re = read_key(&message[..DH_LEN])?;
        self.ss.mix_hash(re.as_bytes());
        self.ss.mix_key(dh(&e, &re)?.as_slice());
        self.ss.mix_key(dh(&self.s, &re)?.as_slice());
        let payload = self.ss.decrypt_and_hash(&message[DH_LEN..])?;
        let (c1, c2) = self.ss.split();
        Ok((
            payload,
            Transport {
                send: c1,
                recv: c2,
                handshake_hash: self.ss.h,
            },
        ))
    }
}

/// The host (responder) side.
pub struct Responder {
    ss: SymmetricState,
    s: StaticSecret,
    re: Option<PublicKey>,
    rs: Option<PublicKey>,
}

impl std::fmt::Debug for Responder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Responder(<noise handshake>)")
    }
}

impl Responder {
    pub fn new(s: &StaticSecret, prologue: &[u8]) -> Self {
        let mut ss = SymmetricState::initialize(prologue);
        ss.mix_hash(PublicKey::from(s).as_bytes()); // pre-message: <- s
        Responder {
            ss,
            s: s.clone(),
            re: None,
            rs: None,
        }
    }

    /// Reads `-> e, es, s, ss`; returns the initiator payload and its static public key.
    pub fn read_message1(&mut self, message: &[u8]) -> Result<(Vec<u8>, [u8; 32])> {
        let min = DH_LEN + DH_LEN + TAG_LEN + TAG_LEN;
        if message.len() < min || message.len() > MAX_MESSAGE_LEN {
            return Err(handshake_error());
        }
        let re = read_key(&message[..DH_LEN])?;
        self.ss.mix_hash(re.as_bytes());
        self.ss.mix_key(dh(&self.s, &re)?.as_slice());
        let s_bytes = self
            .ss
            .decrypt_and_hash(&message[DH_LEN..DH_LEN + DH_LEN + TAG_LEN])?;
        let rs = read_key(&s_bytes)?;
        self.ss.mix_key(dh(&self.s, &rs)?.as_slice());
        let payload = self
            .ss
            .decrypt_and_hash(&message[DH_LEN + DH_LEN + TAG_LEN..])?;
        self.re = Some(re);
        self.rs = Some(rs);
        Ok((payload, rs.to_bytes()))
    }

    /// Writes `<- e, ee, se` with an encrypted payload; returns the message and the transport.
    pub fn write_message2(mut self, payload: &[u8]) -> Result<(Vec<u8>, Transport)> {
        let (re, rs) = match (self.re, self.rs) {
            (Some(re), Some(rs)) => (re, rs),
            _ => return Err(handshake_error()),
        };
        let e = fresh_ephemeral();
        let e_pub = PublicKey::from(&e);
        let mut out = Vec::with_capacity(DH_LEN + TAG_LEN + payload.len());
        out.extend_from_slice(e_pub.as_bytes());
        self.ss.mix_hash(e_pub.as_bytes());
        self.ss.mix_key(dh(&e, &re)?.as_slice());
        self.ss.mix_key(dh(&e, &rs)?.as_slice());
        out.extend(self.ss.encrypt_and_hash(payload)?);
        if out.len() > MAX_MESSAGE_LEN {
            return Err(handshake_error());
        }
        let (c1, c2) = self.ss.split();
        Ok((
            out,
            Transport {
                send: c2,
                recv: c1,
                handshake_hash: self.ss.h,
            },
        ))
    }
}

/// Post-handshake transport (one per physical connection).
pub struct Transport {
    send: CipherState,
    recv: CipherState,
    handshake_hash: [u8; 32],
}

impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transport")
            .field("sent", &self.send.n)
            .field("received", &self.recv.n)
            .finish_non_exhaustive()
    }
}

impl Transport {
    /// Encrypts one transport message (`plaintext` ≤ 65,519 bytes).
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        if plaintext.len() + TAG_LEN > MAX_MESSAGE_LEN {
            return Err(SaqrError::invalid(
                codes::FRAME_TOO_LARGE,
                "noise record too large",
            ));
        }
        self.send.encrypt(&[], plaintext)
    }

    /// Authenticates and decrypts one transport message.
    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        if ciphertext.len() < TAG_LEN || ciphertext.len() > MAX_MESSAGE_LEN {
            return Err(SaqrError::unauthenticated(
                codes::NOISE_DECRYPT,
                "a Noise message failed authentication",
            ));
        }
        self.recv.decrypt(&[], ciphertext)
    }

    /// The final handshake hash `h` — the channel binding value.
    pub fn handshake_hash(&self) -> [u8; 32] {
        self.handshake_hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keypair() -> StaticSecret {
        StaticSecret::from(random_bytes::<32>())
    }

    #[test]
    fn handshake_and_transport_round_trip() {
        assert_eq!(read_key(&[0; 31]).unwrap_err().code, handshake_error().code);
        let host = keypair();
        let device = keypair();
        let p = prologue("host_0123456789abcdef");
        let mut i = Initiator::new(&device, PublicKey::from(&host).to_bytes(), &p);
        let mut r = Responder::new(&host, &p);
        let m1 = i.write_message1(b"hello host").unwrap_or_default();
        let (payload, rs) = r.read_message1(&m1).unwrap_or_default();
        assert_eq!(payload, b"hello host");
        assert_eq!(rs, PublicKey::from(&device).to_bytes());
        let (m2, mut rt) = r
            .write_message2(b"hello device")
            .map_err(|e| e.code)
            .unwrap_or_else(|c| panic!("{c}"));
        let (payload2, mut it) = i
            .read_message2(&m2)
            .map_err(|e| e.code)
            .unwrap_or_else(|c| panic!("{c}"));
        assert_eq!(payload2, b"hello device");
        assert_eq!(it.handshake_hash(), rt.handshake_hash());

        let c = it.encrypt(b"ping").unwrap_or_default();
        assert_eq!(rt.decrypt(&c).unwrap_or_default(), b"ping");
        let c = rt.encrypt(b"pong").unwrap_or_default();
        assert_eq!(it.decrypt(&c).unwrap_or_default(), b"pong");
        // A replayed record fails (the counter moved on).
        assert_eq!(
            it.decrypt(&c).map_err(|e| e.code),
            Err(codes::NOISE_DECRYPT)
        );
    }

    #[test]
    fn wrong_host_key_or_prologue_fails() {
        let host = keypair();
        let impostor = keypair();
        let device = keypair();
        let p = prologue("host_0123456789abcdef");
        // Device pinned the real host; an impostor answering cannot read message 1.
        let mut i = Initiator::new(&device, PublicKey::from(&host).to_bytes(), &p);
        let m1 = i.write_message1(b"x").unwrap_or_default();
        let mut r = Responder::new(&impostor, &p);
        assert_eq!(
            r.read_message1(&m1).map_err(|e| e.code),
            Err(codes::NOISE_HANDSHAKE)
        );
        // Same host, different prologue (another host id): fails.
        let mut r = Responder::new(&host, &prologue("host_other_0000000000"));
        assert_eq!(
            r.read_message1(&m1).map_err(|e| e.code),
            Err(codes::NOISE_HANDSHAKE)
        );
        // Tampered ciphertext: fails.
        let mut tampered = m1.clone();
        if let Some(b) = tampered.last_mut() {
            *b ^= 1;
        }
        let mut r = Responder::new(&host, &p);
        assert_eq!(
            r.read_message1(&tampered).map_err(|e| e.code),
            Err(codes::NOISE_HANDSHAKE)
        );
    }
}
