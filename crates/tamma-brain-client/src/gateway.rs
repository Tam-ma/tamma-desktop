//! What the Tamma AI gateway in front of the full Brain takes now, as its answers under
//! `/v1/workflows/` say ([`GATEWAY_CAPABILITIES_HEADER`]). Only the latest answer for one seat
//! from one gateway counts, an error too: without the header it takes nothing new. Another
//! account or gateway starts with nothing, and nothing is kept across a restart. Lite and
//! device calls send no such header, so they are never read ([`answers_for_full`]).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use reqwest::header::HeaderMap;

use crate::engine::{token_engine, Engine};
use crate::protocol::GATEWAY_CAPABILITIES_HEADER;

/// The gateway's own bounds for the header: a longer one is not its header, and lists nothing.
const MAX_NAMES: usize = 32;
const MAX_BYTES: usize = 1024;

/// The names a reply's header lists: comma-separated, each `[a-z0-9_]+`, spaces allowed around
/// a comma. This is the only place that knows the format.
fn parse(headers: &HeaderMap) -> BTreeSet<String> {
    let values: Vec<&str> = headers
        .get_all(GATEWAY_CAPABILITIES_HEADER)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    let names: Vec<&str> = values
        .iter()
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    if names.len() > MAX_NAMES || values.iter().map(|v| v.len()).sum::<usize>() > MAX_BYTES {
        return BTreeSet::new();
    }
    names
        .into_iter()
        .filter(|name| {
            name.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        })
        .map(str::to_owned)
        .collect()
}

/// Whether the full Brain's gateway answers this request: a path under `/v1/workflows/`, for a
/// run it started, or with no run a seat the edge router does not send to Lite.
pub(crate) fn answers_for_full(path: &str, payload: Option<&[u8]>, free_seat: bool) -> bool {
    #[derive(serde::Deserialize)]
    struct OfRun {
        run_token: Option<String>,
    }
    if !path.starts_with("/v1/workflows/") {
        return false;
    }
    payload
        .and_then(|p| serde_json::from_slice::<OfRun>(p).ok()?.run_token)
        .and_then(|t| token_engine(&t))
        .map_or(!free_seat, |engine| engine == Engine::Full)
}

/// The latest answer's seat (at its gateway, [`crate::github_app::seat_key`]) and capabilities,
/// shared by every client view of one service.
#[derive(Debug, Clone, Default)]
pub struct GatewayCapabilities(Arc<Mutex<(String, BTreeSet<String>)>>);

impl GatewayCapabilities {
    /// Keeps what the answer from `origin` to `bearer`'s seat says, in place of any earlier
    /// one. A seat that names no account is kept as nobody's.
    pub(crate) fn record(&self, origin: &str, bearer: &str, headers: &HeaderMap) {
        let latest = match crate::github_app::seat_key(origin, bearer) {
            Some(seat) => (seat, parse(headers)),
            None => Default::default(),
        };
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = latest;
    }

    /// Whether the latest answer was `origin`'s to `bearer`'s seat, and lists `capability`.
    pub fn supports(&self, origin: &str, bearer: &str, capability: &str) -> bool {
        let Some(seat) = crate::github_app::seat_key(origin, bearer) else {
            return false;
        };
        let latest = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        latest.0 == seat && latest.1.contains(capability)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    fn reply(value: Option<&'static str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        if let Some(v) = value {
            h.insert(GATEWAY_CAPABILITIES_HEADER, HeaderValue::from_static(v));
        }
        h
    }

    /// A bearer that names `account`; `n` sets a refreshed one apart.
    fn seat(account: &str, n: u32) -> String {
        let claims = serde_json::json!({"tid": "t1", "sub": account, "n": n}).to_string();
        ["h.", &crate::device::b64e(claims.as_bytes()), ".s"].concat()
    }

    #[test]
    fn only_the_latest_answer_to_the_same_seat_and_gateway_counts() {
        const A: &str = "https://a.example";
        let (ann, bob) = (&seat("ann", 1), &seat("bob", 1));
        let gateway = GatewayCapabilities::default();
        assert!(!gateway.supports(A, ann, "x"), "no answer yet");
        gateway.record(A, ann, &reply(Some("x, y ,,z9_,Upper,has space")));
        for name in ["x", "y", "z9_"] {
            assert!(gateway.supports(A, ann, name), "{name}");
        }
        for name in ["", "x,", "Upper", "has space"] {
            assert!(!gateway.supports(A, ann, name), "{name}");
        }
        assert!(
            gateway.supports(A, &seat("ann", 2), "x"),
            "a refreshed seat"
        );
        assert!(!gateway.supports(A, bob, "x"), "another account");
        assert!(!gateway.supports("https://b.example", ann, "x"));
        gateway.record(A, ann, &reply(Some("y")));
        assert!(!gateway.supports(A, ann, "x") && gateway.supports(A, ann, "y"));
        gateway.record(A, ann, &reply(None));
        assert!(!gateway.supports(A, ann, "y"), "no header: nothing");
        gateway.record(A, "no claims", &reply(Some("x")));
        assert!(!gateway.supports(A, "no claims", "x"));
    }

    #[test]
    fn a_header_past_the_gateways_bounds_lists_nothing() {
        let header = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(
                GATEWAY_CAPABILITIES_HEADER,
                HeaderValue::from_str(v).expect("header"),
            );
            h
        };
        let names = |n: usize| {
            (0..n)
                .map(|i| format!("n{i}"))
                .collect::<Vec<_>>()
                .join(",")
        };
        assert_eq!(parse(&header(&names(32))).len(), 32);
        assert!(parse(&header(&names(33))).is_empty());
        assert_eq!(parse(&header(&"a".repeat(1024))).len(), 1);
        assert!(parse(&header(&"a".repeat(1025))).is_empty());
    }

    #[test]
    fn only_the_full_gateways_workflow_answers_are_read() {
        let token = |kid: u8| {
            let v = crate::device::b64e(&[kid, 0, 0]);
            serde_json::json!({"run_token": format!("v1.{v}xx")}).to_string()
        };
        let (full, lite) = (token(1), token(128));
        for (path, body, free, read) in [
            ("/v1/workflows/catalog", None, false, true),
            ("/v1/workflows/start", Some("{}"), false, true),
            ("/v1/workflows/start", Some("{}"), true, false),
            ("/v1/workflows/next-step", Some(full.as_str()), false, true),
            ("/v1/workflows/next-step", Some(lite.as_str()), false, false),
            ("/v1/workflows/next-step", Some(full.as_str()), true, true),
            ("/v1/lite/workflows/start", Some("{}"), false, false),
            ("/v1/devices/register", Some("{}"), false, false),
        ] {
            let got = answers_for_full(path, body.map(str::as_bytes), free);
            assert_eq!(got, read, "{path} {body:?} free={free}");
        }
    }
}
