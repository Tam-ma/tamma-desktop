//! Single-writer fencing lease.
//!
//! One connection at a time may send input and resize frames to a terminal. A grant carries:
//!
//! * the PTY **epoch** (which process instance it is for),
//! * the supervisor **session generation** (which daemon run issued it), and
//! * a per-terminal **fence** that strictly increases with every new grant.
//!
//! Every input/resize frame names its fence and a per-lease frame sequence number. Frames from
//! an older fence, from a connection other than the holder, after expiry, or with a sequence
//! number that is not strictly increasing are rejected **before** any byte reaches the OS.
//! Disconnect, timeout, takeover or transfer therefore invalidate all in-flight frames of the
//! previous holder. Read-only observers need no lease.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Connection identity assigned by the transport.
pub type ConnectionId = u64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseGrant {
    pub terminal_id: String,
    pub epoch: String,
    pub session_generation: u64,
    pub fence: u64,
    pub holder: ConnectionId,
    pub principal: String,
    pub ttl_ms: u64,
    /// The grant revoked another holder's lease.
    pub took_over: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum LeaseError {
    #[error("the writer lease is held by another connection (expires in {expires_in_ms} ms)")]
    Held {
        holder: ConnectionId,
        expires_in_ms: u64,
    },
    #[error("no writer lease is held")]
    NoLease,
    #[error("stale fence {presented}; the current fence is {current:?}")]
    StaleFence {
        presented: u64,
        current: Option<u64>,
    },
    #[error("this connection does not hold the writer lease")]
    NotHolder,
    #[error("the writer lease expired")]
    Expired,
    #[error("frame {frame} was already applied (last accepted {last})")]
    DuplicateFrame { frame: u64, last: u64 },
}

#[derive(Debug, Clone)]
struct Lease {
    fence: u64,
    holder: ConnectionId,
    principal: String,
    ttl: Duration,
    expires_at: Instant,
    last_frame: u64,
}

/// Lease state of one terminal (guarded by the terminal's lock).
#[derive(Debug, Clone, Default)]
pub struct LeaseState {
    current: Option<Lease>,
    last_fence: u64,
}

/// Result of an acquisition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acquired {
    pub fence: u64,
    pub took_over: bool,
    /// `true` when this renewed the caller's existing lease (same fence).
    pub renewed: bool,
}

impl LeaseState {
    /// Grants (or renews) the lease. A live lease of another holder is only revoked with
    /// `takeover`.
    pub fn acquire(
        &mut self,
        holder: ConnectionId,
        principal: &str,
        ttl: Duration,
        takeover: bool,
        now: Instant,
    ) -> Result<Acquired, LeaseError> {
        if let Some(cur) = &mut self.current {
            let live = cur.expires_at > now;
            if live && cur.holder == holder {
                cur.ttl = ttl;
                cur.expires_at = now + ttl;
                return Ok(Acquired {
                    fence: cur.fence,
                    took_over: false,
                    renewed: true,
                });
            }
            if live && !takeover {
                return Err(LeaseError::Held {
                    holder: cur.holder,
                    expires_in_ms: millis(cur.expires_at - now),
                });
            }
        }
        let took_over = self
            .current
            .as_ref()
            .is_some_and(|c| c.expires_at > now && c.holder != holder);
        self.last_fence += 1;
        self.current = Some(Lease {
            fence: self.last_fence,
            holder,
            principal: principal.to_owned(),
            ttl,
            expires_at: now + ttl,
            last_frame: 0,
        });
        Ok(Acquired {
            fence: self.last_fence,
            took_over,
            renewed: false,
        })
    }

    /// Validates one input/resize frame and records its sequence number. Accepted activity
    /// extends the lease by its TTL.
    pub fn admit(
        &mut self,
        holder: ConnectionId,
        fence: u64,
        frame: u64,
        now: Instant,
    ) -> Result<(), LeaseError> {
        let Some(cur) = &mut self.current else {
            return Err(if fence > 0 && fence <= self.last_fence {
                LeaseError::StaleFence {
                    presented: fence,
                    current: None,
                }
            } else {
                LeaseError::NoLease
            });
        };
        if fence != cur.fence {
            return Err(LeaseError::StaleFence {
                presented: fence,
                current: Some(cur.fence),
            });
        }
        if cur.holder != holder {
            return Err(LeaseError::NotHolder);
        }
        if cur.expires_at <= now {
            self.current = None;
            return Err(LeaseError::Expired);
        }
        if frame <= cur.last_frame {
            return Err(LeaseError::DuplicateFrame {
                frame,
                last: cur.last_frame,
            });
        }
        cur.last_frame = frame;
        cur.expires_at = now + cur.ttl;
        Ok(())
    }

    /// Releases the lease if `holder` owns it. Returns the released fence.
    pub fn release(&mut self, holder: ConnectionId) -> Option<u64> {
        if self.current.as_ref().is_some_and(|c| c.holder == holder) {
            self.current.take().map(|c| c.fence)
        } else {
            None
        }
    }

    /// Drops any lease (terminal exit).
    pub fn revoke(&mut self) -> Option<u64> {
        self.current.take().map(|c| c.fence)
    }

    /// Current holder and fence, if live.
    pub fn holder(&self, now: Instant) -> Option<(ConnectionId, u64, &str)> {
        self.current
            .as_ref()
            .filter(|c| c.expires_at > now)
            .map(|c| (c.holder, c.fence, c.principal.as_str()))
    }

    pub fn last_fence(&self) -> u64 {
        self.last_fence
    }
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: Duration = Duration::from_secs(30);

    #[test]
    fn one_grant_and_fenced_takeover() {
        let now = Instant::now();
        let mut l = LeaseState::default();
        let a = l.acquire(1, "p", TTL, false, now).unwrap();
        assert!(matches!(
            l.acquire(2, "p", TTL, false, now),
            Err(LeaseError::Held { holder: 1, .. })
        ));
        l.admit(1, a.fence, 1, now).unwrap();
        let b = l.acquire(2, "p", TTL, true, now).unwrap();
        assert!(b.took_over && b.fence > a.fence);
        assert!(matches!(
            l.admit(1, a.fence, 2, now),
            Err(LeaseError::StaleFence { .. })
        ));
        assert!(matches!(
            l.admit(1, b.fence, 2, now),
            Err(LeaseError::NotHolder)
        ));
        l.admit(2, b.fence, 1, now).unwrap();
        assert!(matches!(
            l.admit(2, b.fence, 1, now),
            Err(LeaseError::DuplicateFrame { .. })
        ));
    }

    #[test]
    fn renew_expiry_and_release() {
        let now = Instant::now();
        let mut l = LeaseState::default();
        let a = l
            .acquire(1, "p", Duration::from_millis(10), false, now)
            .unwrap();
        let again = l
            .acquire(1, "p", Duration::from_millis(10), false, now)
            .unwrap();
        assert!(again.renewed && again.fence == a.fence);
        let later = now + Duration::from_millis(50);
        assert!(matches!(
            l.admit(1, a.fence, 1, later),
            Err(LeaseError::Expired)
        ));
        // Expired leases can be taken without takeover.
        let b = l.acquire(2, "p", TTL, false, later).unwrap();
        assert!(!b.took_over);
        assert_eq!(l.release(1), None);
        assert_eq!(l.release(2), Some(b.fence));
        assert!(matches!(
            l.admit(2, b.fence, 1, later),
            Err(LeaseError::StaleFence { current: None, .. })
        ));
    }
}
