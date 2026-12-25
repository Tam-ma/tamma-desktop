//! What the Tamma AI gateway in front of the Brain supports now, as its replies say
//! ([`GATEWAY_CAPABILITIES_HEADER`]). Only the latest reply counts: a gateway rolled back to one
//! that supports less stops the client from sending what it no longer takes. A reply without
//! the header supports nothing, and so does a gateway that has not replied yet.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, PoisonError};

use reqwest::header::HeaderMap;

use crate::protocol::GATEWAY_CAPABILITIES_HEADER;

/// The names a reply's header lists: comma-separated, as in our own client header. This is the
/// only place that knows the format.
fn parse(headers: &HeaderMap) -> BTreeSet<String> {
    headers
        .get_all(GATEWAY_CAPABILITIES_HEADER)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The latest reply's origin and capabilities, shared by every client view of one service.
#[derive(Debug, Clone, Default)]
pub struct GatewayCapabilities(Arc<Mutex<(String, BTreeSet<String>)>>);

impl GatewayCapabilities {
    /// Keeps what the reply from `origin` says, in place of any earlier reply's.
    pub(crate) fn record(&self, origin: &str, headers: &HeaderMap) {
        let latest = (origin.to_owned(), parse(headers));
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = latest;
    }

    /// Whether the latest reply came from `origin` and lists `capability`.
    pub fn supports(&self, origin: &str, capability: &str) -> bool {
        let latest = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        latest.0 == origin && latest.1.contains(capability)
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

    #[test]
    fn only_the_latest_reply_of_the_same_origin_counts() {
        const A: &str = "https://a.example";
        let gateway = GatewayCapabilities::default();
        assert!(!gateway.supports(A, "x"), "no reply yet");
        gateway.record(A, &reply(Some("x, y ,,z")));
        for name in ["x", "y", "z"] {
            assert!(gateway.supports(A, name), "{name}");
        }
        assert!(!gateway.supports(A, "") && !gateway.supports(A, "x,"));
        assert!(
            !gateway.supports("https://b.example", "x"),
            "another origin"
        );
        gateway.record(A, &reply(Some("y")));
        assert!(!gateway.supports(A, "x") && gateway.supports(A, "y"));
        gateway.record(A, &reply(None));
        assert!(
            !gateway.supports(A, "y"),
            "a missing header supports nothing"
        );
    }
}
