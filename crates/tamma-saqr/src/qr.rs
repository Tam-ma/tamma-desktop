//! Pairing QR URI (D7-1 contract; parsed by `apps/mobile/src/pairing/qr.ts`).
//!
//! ```text
//! tamma://pair?v=1&host=<hostId>&hfp=<b64url43>&nfp=<b64url43>&inv=<token>&exp=<unixMs>&r=lan:…,ts:…,cf:…,relay:…
//! ```
//!
//! The QR carries *hints*, never secrets: route hints and mDNS addresses are untrusted until
//! paired authentication succeeds over them. The invitation token supplies authorization
//! entropy; the host stores only its hash.

use crate::error::{codes, Result, SaqrError};
use crate::routes::RouteKind;
use crate::util::is_handle;

pub const QR_PREFIX: &str = "tamma://pair?";
/// Pairing intents live five minutes.
pub const PAIRING_TTL_MS: u64 = 5 * 60_000;
const MAX_ADDRESS: usize = 256;

/// One untrusted route hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteHint {
    pub kind: RouteKind,
    pub address: String,
}

/// A decoded pairing QR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingQr {
    pub host_id: String,
    pub host_signing_fingerprint: String,
    pub host_noise_fingerprint: String,
    pub invitation: String,
    pub expires_at_ms: u64,
    pub routes: Vec<RouteHint>,
}

fn malformed() -> SaqrError {
    SaqrError::invalid(codes::QR_MALFORMED, "not a valid Tamma pairing code")
}

/// `encodeURIComponent` semantics so the TypeScript parser's `decodeURIComponent` round-trips.
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Strict percent-decoding (invalid escapes or UTF-8 → `None`).
pub fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

impl PairingQr {
    pub fn encode(&self) -> String {
        let routes = self
            .routes
            .iter()
            .map(|r| format!("{}:{}", r.kind.hint_code(), r.address))
            .collect::<Vec<_>>()
            .join(",");
        let mut uri = format!(
            "{QR_PREFIX}v=1&host={}&hfp={}&nfp={}&inv={}&exp={}",
            percent_encode(&self.host_id),
            percent_encode(&self.host_signing_fingerprint),
            percent_encode(&self.host_noise_fingerprint),
            percent_encode(&self.invitation),
            self.expires_at_ms
        );
        if !routes.is_empty() {
            uri.push_str("&r=");
            uri.push_str(&percent_encode(&routes));
        }
        uri
    }

    /// Parses and validates a scanned code (mirror of the mobile parser).
    pub fn parse(raw: &str, now_ms: u64) -> Result<PairingQr> {
        let query = raw.strip_prefix(QR_PREFIX).ok_or_else(malformed)?;
        let mut params: Vec<(String, String)> = Vec::new();
        for part in query.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = part.split_once('=').ok_or_else(malformed)?;
            if k.is_empty() {
                return Err(malformed());
            }
            let key = percent_decode(k).ok_or_else(malformed)?;
            if params.iter().any(|(existing, _)| *existing == key) {
                return Err(malformed()); // duplicated keys are ambiguous — refuse
            }
            params.push((key, percent_decode(v).ok_or_else(malformed)?));
        }
        let get = |k: &str| {
            params
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
        };
        if get("v") != Some("1") {
            return Err(SaqrError::invalid(
                codes::QR_UNSUPPORTED_VERSION,
                "this pairing code needs a newer version",
            ));
        }
        let host = get("host").unwrap_or_default();
        let hfp = get("hfp").unwrap_or_default();
        let nfp = get("nfp").unwrap_or_default();
        let inv = get("inv").unwrap_or_default();
        if !is_handle(host, 16, 128)
            || !is_handle(hfp, 43, 43)
            || !is_handle(nfp, 43, 43)
            || !is_handle(inv, 22, 128)
        {
            return Err(malformed());
        }
        let exp: u64 = get("exp")
            .and_then(|e| e.parse().ok())
            .ok_or_else(malformed)?;
        if exp > now_ms.saturating_add(PAIRING_TTL_MS + 60_000) {
            return Err(malformed());
        }
        if exp <= now_ms {
            return Err(SaqrError::expired(
                codes::INVITATION_EXPIRED,
                "the pairing code expired",
            ));
        }
        let mut routes = Vec::new();
        for entry in get("r")
            .unwrap_or_default()
            .split(',')
            .filter(|e| !e.is_empty())
        {
            let (kind, address) = entry.split_once(':').ok_or_else(malformed)?;
            let kind = RouteKind::from_hint_code(kind).ok_or_else(malformed)?;
            if address.is_empty() || address.len() > MAX_ADDRESS {
                return Err(malformed());
            }
            routes.push(RouteHint {
                kind,
                address: address.to_owned(),
            });
        }
        Ok(PairingQr {
            host_id: host.to_owned(),
            host_signing_fingerprint: hfp.to_owned(),
            host_noise_fingerprint: nfp.to_owned(),
            invitation: inv.to_owned(),
            expires_at_ms: exp,
            routes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(now: u64) -> PairingQr {
        PairingQr {
            host_id: "host_0123456789abcdef".into(),
            host_signing_fingerprint: "A".repeat(43),
            host_noise_fingerprint: "B".repeat(43),
            invitation: "inv_0123456789abcdefghij".into(),
            expires_at_ms: now + PAIRING_TTL_MS,
            routes: vec![
                RouteHint {
                    kind: RouteKind::Lan,
                    address: "192.168.1.20:7443".into(),
                },
                RouteHint {
                    kind: RouteKind::Tailscale,
                    address: "host.tailnet.ts.net:7443".into(),
                },
                RouteHint {
                    kind: RouteKind::Tunnel,
                    address: "https://tamma.example.invalid".into(),
                },
                RouteHint {
                    kind: RouteKind::Relay,
                    address: "wss://relay.example.invalid/v1/hosts/host_0123456789abcdef/connect"
                        .into(),
                },
            ],
        }
    }

    #[test]
    fn round_trips_with_route_hints() {
        let now = 1_800_000_000_000;
        let qr = sample(now);
        let uri = qr.encode();
        assert!(uri.starts_with(QR_PREFIX));
        assert_eq!(PairingQr::parse(&uri, now), Ok(qr));
    }

    #[test]
    fn rejects_expired_duplicate_and_far_future_codes() {
        let now = 1_800_000_000_000;
        let uri = sample(now).encode();
        assert_eq!(
            PairingQr::parse(&uri, now + PAIRING_TTL_MS).map_err(|e| e.code),
            Err(codes::INVITATION_EXPIRED)
        );
        assert_eq!(
            PairingQr::parse(&format!("{uri}&v=1"), now).map_err(|e| e.code),
            Err(codes::QR_MALFORMED)
        );
        let mut far = sample(now);
        far.expires_at_ms = now + 60 * 60_000;
        assert_eq!(
            PairingQr::parse(&far.encode(), now).map_err(|e| e.code),
            Err(codes::QR_MALFORMED)
        );
        assert_eq!(
            PairingQr::parse("https://example.invalid", now).map_err(|e| e.code),
            Err(codes::QR_MALFORMED)
        );
        assert_eq!(
            PairingQr::parse(&uri.replace("v=1", "v=2"), now).map_err(|e| e.code),
            Err(codes::QR_UNSUPPORTED_VERSION)
        );
    }
}
