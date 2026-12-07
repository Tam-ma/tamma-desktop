//! Route selection and sequence resumption (MOBILE-REMOTE §4).
//!
//! Preference: **LAN/mDNS → Tailscale → Cloudflare Tunnel (`cloudflared`) → E2EE relay**. A
//! healthy active route stays active (no flapping); on loss the manager falls back to the best
//! healthy route promptly. Every switch bumps the **route generation** so late replies from an
//! old route are discarded and two sessions are never written through at once.
//!
//! Resumption: a subscriber sends its last applied `after_seq` scoped to the host store
//! identity; the host answers with up to [`RESUME_WINDOW`] events (delta) or an authoritative
//! snapshot and a fresh cursor.

use serde::Serialize;

use crate::error::{codes, Result, SaqrError};

/// Transport paths, in preference order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteKind {
    Lan,
    Tailscale,
    Tunnel,
    Relay,
}

impl RouteKind {
    pub const ALL: [RouteKind; 4] = [
        RouteKind::Lan,
        RouteKind::Tailscale,
        RouteKind::Tunnel,
        RouteKind::Relay,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            RouteKind::Lan => "lan",
            RouteKind::Tailscale => "tailscale",
            RouteKind::Tunnel => "tunnel",
            RouteKind::Relay => "relay",
        }
    }

    /// Short code used in QR route hints.
    pub fn hint_code(self) -> &'static str {
        match self {
            RouteKind::Lan => "lan",
            RouteKind::Tailscale => "ts",
            RouteKind::Tunnel => "cf",
            RouteKind::Relay => "relay",
        }
    }

    pub fn from_hint_code(code: &str) -> Option<Self> {
        match code {
            "lan" => Some(RouteKind::Lan),
            "ts" => Some(RouteKind::Tailscale),
            "cf" => Some(RouteKind::Tunnel),
            "relay" => Some(RouteKind::Relay),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        RouteKind::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| SaqrError::invalid(codes::ROUTE_UNKNOWN, "unknown route kind"))
    }
}

/// One configured route and its health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteState {
    pub kind: RouteKind,
    pub address: String,
    pub healthy: bool,
    pub latency_ms: Option<u32>,
    pub last_probe_ms: Option<u64>,
}

/// The result of a selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub kind: RouteKind,
    pub generation: u64,
    pub switched_from: Option<RouteKind>,
}

/// Route manager with generation fencing.
#[derive(Debug, Clone, Default)]
pub struct RouteManager {
    routes: Vec<RouteState>,
    active: Option<RouteKind>,
    pinned: Option<RouteKind>,
    generation: u64,
}

impl RouteManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds or replaces a route (initially unprobed → unhealthy).
    pub fn configure(&mut self, kind: RouteKind, address: &str) {
        self.routes.retain(|r| r.kind != kind);
        self.routes.push(RouteState {
            kind,
            address: address.to_owned(),
            healthy: false,
            latency_ms: None,
            last_probe_ms: None,
        });
        self.routes.sort_by_key(|r| r.kind);
    }

    pub fn remove(&mut self, kind: RouteKind) {
        self.routes.retain(|route| route.kind != kind);
        if self.active == Some(kind) {
            self.active = None;
            self.generation += 1;
        }
    }

    pub fn routes(&self) -> &[RouteState] {
        &self.routes
    }

    pub fn active(&self) -> Option<RouteKind> {
        self.active
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Records a health probe.
    pub fn report(
        &mut self,
        kind: RouteKind,
        healthy: bool,
        latency_ms: Option<u32>,
        now_ms: u64,
    ) -> Result<()> {
        let r = self
            .routes
            .iter_mut()
            .find(|r| r.kind == kind)
            .ok_or_else(|| SaqrError::not_found(codes::ROUTE_UNKNOWN, "route is not configured"))?;
        r.healthy = healthy;
        r.latency_ms = latency_ms;
        r.last_probe_ms = Some(now_ms);
        Ok(())
    }

    /// Pins a route (operator choice) or clears the pin with `None`.
    pub fn pin(&mut self, kind: Option<RouteKind>) -> Result<()> {
        if let Some(k) = kind {
            if !self.routes.iter().any(|r| r.kind == k) {
                return Err(SaqrError::not_found(
                    codes::ROUTE_UNKNOWN,
                    "route is not configured",
                ));
            }
        }
        self.pinned = kind;
        Ok(())
    }

    fn healthy(&self, kind: RouteKind) -> bool {
        self.routes.iter().any(|r| r.kind == kind && r.healthy)
    }

    /// Selects the route to use now: a healthy pin, else the healthy active route (stable),
    /// else the best healthy route. Bumps the generation on every change.
    pub fn select(&mut self) -> Result<Selection> {
        let target = match self.pinned {
            Some(p) if self.healthy(p) => Some(p),
            _ => match self.active {
                Some(a) if self.healthy(a) => Some(a),
                _ => self.routes.iter().find(|r| r.healthy).map(|r| r.kind),
            },
        };
        let Some(kind) = target else {
            if self.active.take().is_some() {
                self.generation += 1;
            }
            return Err(SaqrError::new(
                crate::ErrorKind::Conflict,
                codes::ROUTE_UNAVAILABLE,
                "no healthy route is available",
            ));
        };
        let switched_from = if self.active == Some(kind) {
            None
        } else {
            self.generation += 1;
            self.active.replace(kind)
        };
        Ok(Selection {
            kind,
            generation: self.generation,
            switched_from,
        })
    }

    /// `true` when a reply tagged with `generation` belongs to the current route.
    pub fn is_current(&self, generation: u64) -> bool {
        self.active.is_some() && generation == self.generation
    }
}

/// Maximum events replayed as a delta before falling back to a snapshot.
pub const RESUME_WINDOW: u64 = 128;

/// How the host answers a resuming subscriber.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ResumePlan {
    /// Replay `(after_seq, head]` (≤ 128 events) then stream deltas.
    #[serde(rename_all = "camelCase")]
    Delta { after_seq: u64, head_seq: u64 },
    /// Send an authoritative snapshot and a fresh cursor.
    #[serde(rename_all = "camelCase")]
    Snapshot { reason: &'static str, head_seq: u64 },
}

/// Plans a resume from the subscriber's cursor.
pub fn plan_resume(
    client_store_id: Option<&str>,
    after_seq: Option<u64>,
    host_store_id: &str,
    head_seq: u64,
) -> ResumePlan {
    let snapshot = |reason| ResumePlan::Snapshot { reason, head_seq };
    match (client_store_id, after_seq) {
        (Some(s), _) if s != host_store_id => snapshot("store-changed"),
        (None, _) | (_, None) => snapshot("no-cursor"),
        (Some(_), Some(after)) if after > head_seq => snapshot("cursor-ahead"),
        (Some(_), Some(after)) if head_seq - after > RESUME_WINDOW => snapshot("gap-too-large"),
        (Some(_), Some(after)) => ResumePlan::Delta {
            after_seq: after,
            head_seq,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> RouteManager {
        let mut m = RouteManager::new();
        m.configure(RouteKind::Relay, "wss://relay.example.invalid");
        m.configure(RouteKind::Lan, "192.168.1.2:7443");
        m.configure(RouteKind::Tunnel, "https://t.example.invalid");
        m.configure(RouteKind::Tailscale, "host.ts.net:7443");
        m
    }

    #[test]
    fn prefers_lan_then_tailscale_then_tunnel_then_relay() {
        let mut m = manager();
        assert_eq!(
            m.select().map_err(|e| e.code),
            Err(codes::ROUTE_UNAVAILABLE)
        );
        for k in RouteKind::ALL {
            m.report(k, true, Some(5), 1).unwrap();
        }
        let s = m.select().unwrap();
        assert_eq!((s.kind, s.switched_from), (RouteKind::Lan, None));
        let g1 = s.generation;
        m.report(RouteKind::Lan, false, None, 2).unwrap();
        let s = m.select().unwrap();
        assert_eq!(
            (s.kind, s.switched_from),
            (RouteKind::Tailscale, Some(RouteKind::Lan))
        );
        assert!(s.generation > g1 && !m.is_current(g1) && m.is_current(s.generation));
        m.report(RouteKind::Tailscale, false, None, 3).unwrap();
        assert_eq!(m.select().unwrap().kind, RouteKind::Tunnel);
        m.report(RouteKind::Tunnel, false, None, 4).unwrap();
        assert_eq!(m.select().unwrap().kind, RouteKind::Relay);
        // LAN recovers, but a healthy active route stays stable.
        m.report(RouteKind::Lan, true, Some(1), 5).unwrap();
        let s = m.select().unwrap();
        assert_eq!((s.kind, s.switched_from), (RouteKind::Relay, None));
        // An explicit pin moves it.
        m.pin(Some(RouteKind::Lan)).unwrap();
        assert_eq!(m.select().unwrap().kind, RouteKind::Lan);
    }

    #[test]
    fn healthy_fallback_stays_active_until_pin_recovers() {
        let mut m = manager();
        m.pin(Some(RouteKind::Tunnel)).unwrap();
        m.report(RouteKind::Relay, true, None, 1).unwrap();
        let fallback = m.select().unwrap();
        m.report(RouteKind::Lan, true, None, 2).unwrap();
        assert_eq!(m.select().unwrap(), fallback);
        m.report(RouteKind::Tunnel, true, None, 3).unwrap();
        let pinned = m.select().unwrap();
        assert_eq!(pinned.kind, RouteKind::Tunnel);
        assert_eq!(pinned.switched_from, Some(RouteKind::Relay));
    }

    #[test]
    fn resume_plans() {
        assert_eq!(
            plan_resume(Some("s"), Some(10), "s", 100),
            ResumePlan::Delta {
                after_seq: 10,
                head_seq: 100
            }
        );
        assert_eq!(
            plan_resume(Some("s"), Some(0), "s", 200),
            ResumePlan::Snapshot {
                reason: "gap-too-large",
                head_seq: 200
            }
        );
        assert_eq!(
            plan_resume(Some("old"), Some(10), "s", 20),
            ResumePlan::Snapshot {
                reason: "store-changed",
                head_seq: 20
            }
        );
        assert_eq!(
            plan_resume(Some("s"), None, "s", 20),
            ResumePlan::Snapshot {
                reason: "no-cursor",
                head_seq: 20
            }
        );
        assert_eq!(
            plan_resume(Some("s"), Some(30), "s", 20),
            ResumePlan::Snapshot {
                reason: "cursor-ahead",
                head_seq: 20
            }
        );
    }
}
