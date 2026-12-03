//! Background seat refresh: renews the stored seat about a minute before it expires, so an
//! idle app does not come back to an expired sign-in (and a copy that mirrors its seat does
//! not stall).
//!
//! There is one refresh path: [`crate::auth_flow::SeatAuth::refresh_ahead`] runs the same
//! refresh as a request's lazy one, under the same lock, and re-checks the stored session under
//! it, so a refresh value is never presented by both.
//!
//! - Runs only with Tamma AI on, signed in with a refresh value, and never with
//!   `TAMMA_BORROWED_SEAT=1`.
//! - Sleeps until the next deadline; sign-in, sign-out and settings changes wake it.
//! - Retries, with backoff and never past the seat's expiry plus [`RETRY_GRACE_MS`], only what
//!   provably used nothing up: a failure to connect (nothing was sent) or `429`. Any other
//!   failure stops it for that session. After a lost answer or a `5xx` the refresh value may
//!   be used up, so [`crate::auth_flow::SeatAuth`] has already dropped it and it is never sent
//!   again; `invalid_grant`, reuse or a revoked device keep their existing handling.
//! - Two refreshes are at least [`MIN_REFRESH_GAP_MS`] apart.

use std::sync::{Arc, Weak};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::auth_flow::RefreshAhead;
use crate::device::{now_ms, REFRESH_SKEW_MS};
use crate::error::BrainClientError;
use crate::service::BrainService;

/// Retry delays after a transient failure; the last one repeats.
pub const DEFAULT_REFRESH_BACKOFF: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];

/// How long past the seat's expiry a transient failure is still retried.
pub const RETRY_GRACE_MS: u64 = 30_000;

/// Shortest time between two background refreshes, so a seat minted already inside the
/// refresh window (a portal handing out very short seats) is not refreshed back to back.
pub const MIN_REFRESH_GAP_MS: u64 = 30_000;

/// Recheck while another refresh is in flight (its end also wakes the refresher).
const BUSY_RECHECK: Duration = Duration::from_secs(1);

/// Longest sleep between checks when nothing wakes the refresher (a safety net only).
const IDLE_RECHECK: Duration = Duration::from_secs(600);

/// When the stored session is next due for a refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Nothing to refresh: signed out, no refresh value, no expiry, Tamma AI off or borrowed.
    Idle,
    /// Another refresh is in flight: look again when it ends.
    Busy,
    /// Refresh at `due_ms`; the seat expires at `expires_ms`.
    At { due_ms: u64, expires_ms: u64 },
}

impl Plan {
    pub(crate) fn for_expiry(expires_ms: u64) -> Self {
        Plan::At {
            due_ms: expires_ms.saturating_sub(REFRESH_SKEW_MS),
            expires_ms,
        }
    }
}

/// The delay before retry number `attempt` (0-based), or `None` when it would land later than
/// the seat's expiry plus [`RETRY_GRACE_MS`].
pub fn retry_delay(
    backoff: &[Duration],
    attempt: usize,
    now_ms: u64,
    expires_ms: u64,
) -> Option<Duration> {
    let d = *backoff.get(attempt).or(backoff.last())?;
    let at = now_ms.saturating_add(u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    (at <= expires_ms.saturating_add(RETRY_GRACE_MS)).then_some(d)
}

/// Safe to retry with the same refresh value: nothing was sent (a refresh maps every failure
/// after sending to `OutcomeUnknown`), or the portal said it was too busy to look at it.
pub fn is_transient(e: &BrainClientError) -> bool {
    crate::auth_flow::nothing_used_up(e)
}

/// Progress on one session, identified by its expiry.
#[derive(Debug)]
struct Track {
    expires_ms: u64,
    next_try_ms: u64,
    attempt: usize,
    stopped: bool,
}

pub(crate) async fn run(
    svc: Weak<BrainService>,
    wake: Arc<tokio::sync::Notify>,
    cancel: CancellationToken,
    backoff: Vec<Duration>,
) {
    let mut track: Option<Track> = None;
    let mut last_refresh_ms: Option<u64> = None;
    loop {
        if cancel.is_cancelled() {
            return;
        }
        let Some(plan) = svc.upgrade().map(|s| s.refresh_plan()) else {
            return;
        };
        let wait = match plan {
            Plan::Busy => BUSY_RECHECK,
            Plan::Idle => {
                track = None;
                IDLE_RECHECK
            }
            Plan::At { due_ms, expires_ms } => {
                let t = match track.take() {
                    Some(t) if t.expires_ms == expires_ms => t,
                    _ => Track {
                        expires_ms,
                        next_try_ms: due_ms.max(
                            last_refresh_ms.map_or(0, |l| l.saturating_add(MIN_REFRESH_GAP_MS)),
                        ),
                        attempt: 0,
                        stopped: false,
                    },
                };
                let now = now_ms();
                if t.stopped {
                    track = Some(t);
                    IDLE_RECHECK
                } else if now < t.next_try_ms {
                    let w = Duration::from_millis(t.next_try_ms - now);
                    track = Some(t);
                    w
                } else {
                    let Some(s) = svc.upgrade() else {
                        return;
                    };
                    // Not cancelled midway: the portal may already have rotated the value, and
                    // the new one must be stored (the request is bounded by the HTTP timeout,
                    // and shutdown waits for it only up to its drain timeout).
                    let result = s.refresh_ahead().await;
                    drop(s);
                    if matches!(result, Ok(RefreshAhead::Refreshed)) {
                        last_refresh_ms = Some(now_ms());
                    }
                    track = next(t, result, &backoff);
                    continue;
                }
            }
        };
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = wake.notified() => {}
            _ = tokio::time::sleep(wait.min(IDLE_RECHECK)) => {}
        }
    }
}

/// The track after one attempt (`None`: plan afresh from the stored session).
fn next(
    mut t: Track,
    result: Result<RefreshAhead, BrainClientError>,
    backoff: &[Duration],
) -> Option<Track> {
    match result {
        // Tamma AI off: plan again (it is idle until turned on).
        Ok(RefreshAhead::Refreshed | RefreshAhead::Disabled)
        | Err(BrainClientError::NotSignedIn) => None,
        Ok(RefreshAhead::NotDue) => {
            // Not due yet under the lock (the clock moved, or a refresh with the same expiry):
            // look again shortly rather than spin.
            t.next_try_ms = now_ms().saturating_add(1_000);
            Some(t)
        }
        Ok(RefreshAhead::NotRefreshable) => {
            t.stopped = true;
            Some(t)
        }
        Err(e) if is_transient(&e) => {
            match retry_delay(backoff, t.attempt, now_ms(), t.expires_ms) {
                Some(d) => {
                    tracing::debug!(code = %e.stable_code(), attempt = t.attempt, "background seat refresh failed; retrying");
                    t.attempt += 1;
                    t.next_try_ms =
                        now_ms().saturating_add(u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
                }
                None => {
                    tracing::debug!(code = %e.stable_code(), "background seat refresh gave up at expiry");
                    t.stopped = true;
                }
            }
            Some(t)
        }
        Err(e) => {
            tracing::info!(code = %e.stable_code(), "background seat refresh stopped");
            t.stopped = true;
            Some(t)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn retry_delays_follow_the_backoff_and_cap_at_the_last() {
        let b = DEFAULT_REFRESH_BACKOFF;
        let far = 10_000_000;
        assert_eq!(retry_delay(&b, 0, 0, far), Some(Duration::from_secs(5)));
        assert_eq!(retry_delay(&b, 1, 0, far), Some(Duration::from_secs(15)));
        assert_eq!(retry_delay(&b, 2, 0, far), Some(Duration::from_secs(60)));
        assert_eq!(retry_delay(&b, 9, 0, far), Some(Duration::from_secs(60)));
        assert_eq!(retry_delay(&[], 0, 0, far), None);
    }

    #[test]
    fn retries_never_go_past_expiry_plus_grace() {
        let b = [ms(5_000)];
        let expires = 100_000;
        assert!(retry_delay(&b, 0, expires + RETRY_GRACE_MS - 5_000, expires).is_some());
        assert!(retry_delay(&b, 0, expires + RETRY_GRACE_MS - 4_999, expires).is_none());
    }

    #[test]
    fn only_connect_failures_and_429_are_retried() {
        let api = |status| BrainClientError::Api {
            status,
            code: None,
            message: String::new(),
            retry_after_ms: None,
        };
        assert!(is_transient(&BrainClientError::Transport(
            "connection failed".into()
        )));
        assert!(is_transient(&api(429)));
        for status in [500, 502, 503, 504] {
            assert!(!is_transient(&api(status)), "{status}");
        }
        assert!(!is_transient(&BrainClientError::OutcomeUnknown(
            "request timed out".into()
        )));
        assert!(!is_transient(&api(400)));
        assert!(!is_transient(&api(401)));
        assert!(!is_transient(&BrainClientError::Protocol("x".into())));
    }

    #[test]
    fn a_definitive_failure_stops_and_success_replans() {
        let t = || Track {
            expires_ms: 1,
            next_try_ms: 0,
            attempt: 0,
            stopped: false,
        };
        let api401 = BrainClientError::Api {
            status: 401,
            code: None,
            message: "INVALID_GRANT".into(),
            retry_after_ms: None,
        };
        assert!(next(t(), Err(api401), &DEFAULT_REFRESH_BACKOFF).is_some_and(|t| t.stopped));
        assert!(next(t(), Ok(RefreshAhead::Refreshed), &DEFAULT_REFRESH_BACKOFF).is_none());
        assert!(next(
            t(),
            Ok(RefreshAhead::NotRefreshable),
            &DEFAULT_REFRESH_BACKOFF
        )
        .is_some_and(|t| t.stopped));
    }
}
