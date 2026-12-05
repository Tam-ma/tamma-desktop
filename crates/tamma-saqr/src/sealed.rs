//! XChaCha20-Poly1305 offline envelopes (MOBILE-REMOTE §3, §5) — the body of a holdable relay
//! frame, byte-compatible with `@tamma/saqr-protocol/sealed`.
//!
//! ```text
//! sealed body (inside relay envelope v1, after the routing header)
//! offset  size  field
//! 0       2     magic "TS" (0x54 0x53)
//! 2       1     sealed version (1)
//! 3       1     purpose (1 phone-to-host, 2 host-to-phone, 3 local-storage)
//! 4       4     epoch (u32 BE)
//! 8       8     expiresAt (unix ms, u64 BE)
//! 16      24    nonce (fresh 192-bit random per encryption)
//! 40      ...   XChaCha20-Poly1305 ciphertext ‖ tag
//! ```
//!
//! * **Key:** `HKDF-SHA256(ikm = per-device per-epoch envelope secret, salt =
//!   "tamma-saqr/envelope/v1", info = "tamma-saqr/v1/<purpose>\0<hostId>\0<deviceId>\0" ‖
//!   epoch_be32)` — purpose-separated, versioned labels.
//! * **AAD:** `"tamma-saqr/sealed/v1\0" ‖ purpose ‖ epoch_be32 ‖ expiresAt_be64 ‖
//!   u16be(len) ‖ routing-header bytes` — so a frame cannot be re-routed, re-purposed,
//!   re-epoched or have its expiry extended without failing authentication.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::envelope::{decode_envelope, encode_envelope, FrameHeader};
use crate::error::{codes, Result, SaqrError};
use crate::util::random_bytes;

pub const SEALED_MAGIC: [u8; 2] = [0x54, 0x53];
pub const SEALED_VERSION: u8 = 1;
pub const SEALED_PREFIX_LEN: usize = 40;
pub const NONCE_LEN: usize = 24;
const HKDF_SALT: &[u8] = b"tamma-saqr/envelope/v1";
const AAD_LABEL: &[u8] = b"tamma-saqr/sealed/v1\0";
/// Envelopes may not claim an expiry further out than the relay's 24 h hold TTL (+ skew).
pub const MAX_ENVELOPE_TTL_MS: u64 = 24 * 60 * 60 * 1000 + 5 * 60 * 1000;

/// Purpose separation for envelope keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    PhoneToHost,
    HostToPhone,
    LocalStorage,
    /// Desktop-to-desktop project peer messages (same signed-in user only).
    DesktopPeer,
}

impl Purpose {
    pub fn label(self) -> &'static str {
        match self {
            Purpose::PhoneToHost => "phone-to-host",
            Purpose::HostToPhone => "host-to-phone",
            Purpose::LocalStorage => "local-storage",
            Purpose::DesktopPeer => "desktop-peer",
        }
    }

    pub fn code(self) -> u8 {
        match self {
            Purpose::PhoneToHost => 1,
            Purpose::HostToPhone => 2,
            Purpose::LocalStorage => 3,
            Purpose::DesktopPeer => 4,
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Purpose::PhoneToHost),
            2 => Some(Purpose::HostToPhone),
            3 => Some(Purpose::LocalStorage),
            4 => Some(Purpose::DesktopPeer),
            _ => None,
        }
    }
}

/// The scope a key is derived for.
#[derive(Debug, Clone, Copy)]
pub struct Scope<'a> {
    pub purpose: Purpose,
    pub host_id: &'a str,
    pub device_id: &'a str,
    pub epoch: u32,
}

/// HKDF-SHA256 derivation of the per-purpose envelope key.
pub fn derive_key(secret: &[u8; 32], scope: &Scope<'_>) -> Zeroizing<[u8; 32]> {
    let mut info = Vec::with_capacity(64 + scope.host_id.len() + scope.device_id.len());
    info.extend_from_slice(b"tamma-saqr/v1/");
    info.extend_from_slice(scope.purpose.label().as_bytes());
    info.push(0);
    info.extend_from_slice(scope.host_id.as_bytes());
    info.push(0);
    info.extend_from_slice(scope.device_id.as_bytes());
    info.push(0);
    info.extend_from_slice(&scope.epoch.to_be_bytes());
    let hk = Hkdf::<Sha256>::new(Some(HKDF_SALT), secret);
    let mut okm = Zeroizing::new([0u8; 32]);
    // 32 bytes is far below HKDF-SHA256's output limit.
    hk.expand(&info, okm.as_mut_slice())
        .expect("invariant: 32 bytes is below HKDF-SHA256 output limit");
    okm
}

/// The associated data binding routing header, purpose, epoch and expiry.
pub fn aad(header_bytes: &[u8], purpose: Purpose, epoch: u32, expires_at_ms: u64) -> Vec<u8> {
    let mut a = Vec::with_capacity(AAD_LABEL.len() + 15 + header_bytes.len());
    a.extend_from_slice(AAD_LABEL);
    a.push(purpose.code());
    a.extend_from_slice(&epoch.to_be_bytes());
    a.extend_from_slice(&expires_at_ms.to_be_bytes());
    a.extend_from_slice(
        &u16::try_from(header_bytes.len())
            .unwrap_or(u16::MAX)
            .to_be_bytes(),
    );
    a.extend_from_slice(header_bytes);
    a
}

/// Seals `plaintext` into a complete relay frame (envelope v1 + sealed body).
pub fn seal(
    secret: &[u8; 32],
    header: &FrameHeader,
    purpose: Purpose,
    epoch: u32,
    expires_at_ms: u64,
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    seal_with_nonce(
        secret,
        header,
        purpose,
        epoch,
        expires_at_ms,
        &random_bytes::<NONCE_LEN>(),
        plaintext,
    )
}

/// [`seal`] with a caller-chosen nonce. **Only for pinned test vectors** — production callers
/// must use [`seal`], which draws a fresh random nonce per encryption.
#[doc(hidden)]
pub fn seal_with_nonce(
    secret: &[u8; 32],
    header: &FrameHeader,
    purpose: Purpose,
    epoch: u32,
    expires_at_ms: u64,
    nonce: &[u8; NONCE_LEN],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let header_bytes = header.to_bytes()?;
    let key = derive_key(
        secret,
        &Scope {
            purpose,
            host_id: &header.host_id,
            device_id: &header.device_id,
            epoch,
        },
    );
    let ct = XChaCha20Poly1305::new(key.as_slice().into())
        .encrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: plaintext,
                aad: &aad(&header_bytes, purpose, epoch, expires_at_ms),
            },
        )
        .map_err(|_| SaqrError::internal("envelope encryption failed"))?;
    let mut body = Vec::with_capacity(SEALED_PREFIX_LEN + ct.len());
    body.extend_from_slice(&SEALED_MAGIC);
    body.push(SEALED_VERSION);
    body.push(purpose.code());
    body.extend_from_slice(&epoch.to_be_bytes());
    body.extend_from_slice(&expires_at_ms.to_be_bytes());
    body.extend_from_slice(nonce);
    body.extend_from_slice(&ct);
    encode_envelope(header, &body)
}

/// A parsed (still encrypted) sealed frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedFrame<'a> {
    pub header: FrameHeader,
    pub header_bytes: &'a [u8],
    pub purpose: Purpose,
    pub epoch: u32,
    pub expires_at_ms: u64,
    pub nonce: &'a [u8],
    pub ciphertext: &'a [u8],
}

fn malformed() -> SaqrError {
    SaqrError::invalid(codes::ENVELOPE_MALFORMED, "sealed envelope is malformed")
}

/// Parses the envelope and the sealed prefix (no decryption).
pub fn parse(frame: &[u8]) -> Result<SealedFrame<'_>> {
    let env = decode_envelope(frame)?;
    let b = env.body;
    if b.len() < SEALED_PREFIX_LEN + 16 || b[..2] != SEALED_MAGIC || b[2] != SEALED_VERSION {
        return Err(malformed());
    }
    let purpose = Purpose::from_code(b[3]).ok_or_else(malformed)?;
    let epoch = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
    let mut exp = [0u8; 8];
    exp.copy_from_slice(&b[8..16]);
    Ok(SealedFrame {
        header: env.header,
        header_bytes: env.header_bytes,
        purpose,
        epoch,
        expires_at_ms: u64::from_be_bytes(exp),
        nonce: &b[16..40],
        ciphertext: &b[40..],
    })
}

impl SealedFrame<'_> {
    /// Checks expiry, derives the scoped key and authenticates + decrypts.
    pub fn open(&self, secret: &[u8; 32], now_ms: u64) -> Result<Zeroizing<Vec<u8>>> {
        if self.expires_at_ms <= now_ms {
            return Err(SaqrError::expired(
                codes::ENVELOPE_EXPIRED,
                "the envelope expired before it was opened",
            ));
        }
        if self.expires_at_ms - now_ms > MAX_ENVELOPE_TTL_MS {
            return Err(malformed());
        }
        let key = derive_key(
            secret,
            &Scope {
                purpose: self.purpose,
                host_id: &self.header.host_id,
                device_id: &self.header.device_id,
                epoch: self.epoch,
            },
        );
        XChaCha20Poly1305::new(key.as_slice().into())
            .decrypt(
                XNonce::from_slice(self.nonce),
                Payload {
                    msg: self.ciphertext,
                    aad: &aad(
                        self.header_bytes,
                        self.purpose,
                        self.epoch,
                        self.expires_at_ms,
                    ),
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| {
                SaqrError::unauthenticated(
                    codes::ENVELOPE_AUTH,
                    "the envelope failed authentication",
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envelope::FrameType;

    fn header() -> FrameHeader {
        FrameHeader {
            v: 1,
            host_id: "host_0123456789abcdef".into(),
            device_id: "device_01".into(),
            frame_type: FrameType::Command,
            holdable: true,
            command_id: Some("cmd_0001".into()),
            dedupe_key: None,
        }
    }

    #[test]
    fn seal_open_and_tamper_detection() {
        let unsealed = encode_envelope(&header(), b"plain").unwrap();
        assert_eq!(
            parse(&unsealed).unwrap_err().code,
            codes::ENVELOPE_MALFORMED
        );
        let secret = random_bytes::<32>();
        let now = 1_800_000_000_000;
        let frame = seal(
            &secret,
            &header(),
            Purpose::PhoneToHost,
            3,
            now + 60_000,
            b"{\"m\":1}",
        )
        .unwrap();
        let parsed = parse(&frame).unwrap();
        assert_eq!(parsed.epoch, 3);
        let opened = parsed.open(&secret, now).unwrap();
        assert_eq!(opened.as_slice(), b"{\"m\":1}");
        assert_eq!(
            parsed
                .open(&secret, now + 60_000)
                .map(|_| ())
                .map_err(|e| e.code),
            Err(codes::ENVELOPE_EXPIRED)
        );
        let other = random_bytes::<32>();
        assert_eq!(
            parsed.open(&other, now).map(|_| ()).map_err(|e| e.code),
            Err(codes::ENVELOPE_AUTH)
        );

        // Re-routing to another device (header rewritten) fails authentication.
        let mut h2 = header();
        h2.device_id = "device_02".into();
        let body_start = frame.len() - parsed.ciphertext.len() - SEALED_PREFIX_LEN;
        let rerouted = encode_envelope(&h2, &frame[body_start..]).unwrap();
        let p2 = parse(&rerouted).unwrap();
        assert_eq!(
            p2.open(&secret, now).map(|_| ()).map_err(|e| e.code),
            Err(codes::ENVELOPE_AUTH)
        );

        // Extending the expiry (prefix rewrite) fails authentication.
        let mut extended = frame.clone();
        let exp_at = body_start + 8;
        extended[exp_at..exp_at + 8].copy_from_slice(&(now + 120_000).to_be_bytes());
        let p3 = parse(&extended).unwrap();
        assert_eq!(
            p3.open(&secret, now).map(|_| ()).map_err(|e| e.code),
            Err(codes::ENVELOPE_AUTH)
        );
    }

    #[test]
    fn purposes_derive_distinct_keys_and_nonces_are_fresh() {
        let secret = random_bytes::<32>();
        let scope = |purpose| Scope {
            purpose,
            host_id: "h",
            device_id: "d",
            epoch: 1,
        };
        let a = derive_key(&secret, &scope(Purpose::PhoneToHost));
        let b = derive_key(&secret, &scope(Purpose::HostToPhone));
        let c = derive_key(&secret, &scope(Purpose::LocalStorage));
        assert!(a != b && b != c && a != c);
        let f1 = seal(&secret, &header(), Purpose::PhoneToHost, 1, 2, b"x").unwrap();
        let f2 = seal(&secret, &header(), Purpose::PhoneToHost, 1, 2, b"x").unwrap();
        assert_ne!(parse(&f1).unwrap().nonce, parse(&f2).unwrap().nonce);
    }
}
