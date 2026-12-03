//! Ties a daemon Tamma Desktop launched (`--desktop-child`) to the app that launched it.
//!
//! The app hands the daemon its per-launch user-session secret over stdin and then closes the
//! pipe, so nothing else tells the daemon the app is gone. Without this watch a daemon outlives
//! a crashed or force-quit app, keeps the state root lock, and the next app can only attach to it
//! without a user session. The watch records the parent process at startup and polls it:
//!
//! * Unix: the parent pid changes once the parent exits (the daemon is re-parented to `init`,
//!   `launchd` or a subreaper).
//! * Windows: the parent pid from a process snapshot, checked by its creation time (a recycled
//!   pid is not the app) and its handle's signaled state (an exited app another program still
//!   holds a handle to is gone too).
//!
//! The app also passes its own pid ([`DESKTOP_PID_ENV`]): if the daemon's parent is already
//! someone else when it first looks, the app exited while the daemon was starting.
//!
//! When the parent is gone the daemon drains exactly as for `daemon.shutdown`: live turns end,
//! committed events are flushed, the lock is released. In-flight thread attempts are sealed
//! `interrupted` and re-queued by the next daemon's restart recovery, so no work is lost. The
//! watch never runs for a daemon started from the command line or for unattended use.

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

/// Environment variable carrying the launching app's pid. An environment variable rather than a
/// flag, so an older `tammad` found on `PATH` ignores it instead of refusing to start.
pub const DESKTOP_PID_ENV: &str = "TAMMA_DESKTOP_PID";

const NOT_WATCHING: u8 = 0;
const ALIVE: u8 = 1;
const GONE: u8 = 2;

/// What this process's watch last saw (one daemon per process; in-process daemons never watch).
static PARENT: AtomicU8 = AtomicU8::new(NOT_WATCHING);

/// Whether the app that launched this daemon is still running: `None` when this daemon does not
/// watch a parent (started on the command line, unattended, or embedded).
pub fn parent_alive() -> Option<bool> {
    match PARENT.load(Ordering::SeqCst) {
        ALIVE => Some(true),
        GONE => Some(false),
        _ => None,
    }
}

/// How often the parent is checked.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// The process that launched this daemon, as recorded at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentProbe {
    pid: u32,
    /// Windows: the parent's creation time, so a recycled pid reads as gone.
    #[cfg(windows)]
    created: u64,
}

impl ParentProbe {
    /// Records the current parent. `None` when the parent is already gone: it is `init` (or, on
    /// Windows, cannot be identified), or it is not `expected`, the pid the app passed in
    /// [`DESKTOP_PID_ENV`]. Callers treat `None` as "the app is gone".
    pub fn current(expected: Option<u32>) -> Option<Self> {
        #[cfg(unix)]
        {
            let pid = std::os::unix::process::parent_id();
            (pid > 1 && expected.is_none_or(|e| e == pid)).then_some(ParentProbe { pid })
        }
        #[cfg(windows)]
        {
            use crate::ipc::win_peer::{process_creation_time, try_process_parents};
            let me = std::process::id();
            let parents = (0..5).find_map(|_| try_process_parents().ok())?;
            let pid = *parents.get(&me)?;
            if expected.is_some_and(|e| e != pid) {
                return None;
            }
            let created = process_creation_time(pid)?;
            // A real parent cannot have been created after its child.
            let mine = process_creation_time(me)?;
            let probe = ParentProbe { pid, created };
            (created <= mine && probe.alive()).then_some(probe)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = expected;
            None
        }
    }

    /// The pid passed in [`DESKTOP_PID_ENV`], if any.
    pub fn expected_from_env() -> Option<u32> {
        std::env::var(DESKTOP_PID_ENV).ok()?.trim().parse().ok()
    }

    /// The recorded parent's pid (for logs).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Whether the recorded parent is still running.
    pub fn alive(&self) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::process::parent_id() == self.pid
        }
        #[cfg(windows)]
        {
            crate::ipc::win_peer::process_running(self.pid, self.created)
        }
        #[cfg(not(any(unix, windows)))]
        {
            true
        }
    }
}

/// Resolves once `alive` first reports `false`, checking every `interval`.
pub async fn parent_gone(mut alive: impl FnMut() -> bool, interval: Duration) {
    let mut tick = tokio::time::interval(interval);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if !alive() {
            return;
        }
    }
}

/// Cancels `shutdown` (a graceful drain) once the process that launched this daemon exits, and
/// reports what it sees through [`parent_alive`]. `expected` is the app's own pid
/// ([`ParentProbe::expected_from_env`]). Ends quietly when `shutdown` is cancelled otherwise.
pub fn spawn(shutdown: CancellationToken, expected: Option<u32>) -> tokio::task::JoinHandle<()> {
    let probe = ParentProbe::current(expected);
    // Known before the daemon answers anyone, so `daemon.status` never reports a gap.
    PARENT.store(if probe.is_some() { ALIVE } else { GONE }, Ordering::SeqCst);
    tokio::spawn(watch(probe, shutdown, POLL_INTERVAL, &PARENT))
}

async fn watch(
    probe: Option<ParentProbe>,
    shutdown: CancellationToken,
    interval: Duration,
    seen: &AtomicU8,
) {
    let Some(probe) = probe else {
        seen.store(GONE, Ordering::SeqCst);
        tracing::warn!("Tamma Desktop exited before its background service started; stopping");
        shutdown.cancel();
        return;
    };
    seen.store(ALIVE, Ordering::SeqCst);
    tracing::info!(
        parent = probe.pid(),
        "watching the app that launched this service"
    );
    tokio::select! {
        () = parent_gone(|| probe.alive(), interval) => {
            seen.store(GONE, Ordering::SeqCst);
            tracing::warn!("Tamma Desktop is gone; stopping its background service");
            shutdown.cancel();
        }
        () = shutdown.cancelled() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use std::sync::Arc;

    const FAST: Duration = Duration::from_millis(5);

    #[test]
    fn the_test_runner_is_a_live_parent() {
        let probe = ParentProbe::current(None).expect("the test runner has a parent");
        assert!(probe.alive());
        assert_eq!(ParentProbe::current(Some(probe.pid())), Some(probe));
    }

    /// The app passed its pid but the daemon's parent is someone else: the app exited while the
    /// daemon was starting and the daemon was re-parented (e.g. to a subreaper).
    #[test]
    fn a_parent_that_is_not_the_app_means_the_app_is_gone() {
        let parent = ParentProbe::current(None).expect("parent").pid();
        assert_eq!(ParentProbe::current(Some(parent.wrapping_add(1))), None);
    }

    #[tokio::test]
    async fn drains_once_the_parent_is_gone() {
        let checks = Arc::new(AtomicU32::new(0));
        let seen = checks.clone();
        let token = CancellationToken::new();
        let watched = token.clone();
        let task = tokio::spawn(async move {
            parent_gone(move || seen.fetch_add(1, Ordering::SeqCst) < 3, FAST).await;
            watched.cancel();
        });
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("watch ends")
            .unwrap();
        assert!(token.is_cancelled());
        assert_eq!(checks.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn an_already_orphaned_daemon_stops_at_once() {
        let token = CancellationToken::new();
        let seen = AtomicU8::new(NOT_WATCHING);
        watch(None, token.clone(), FAST, &seen).await;
        assert!(token.is_cancelled());
        assert_eq!(seen.load(Ordering::SeqCst), GONE);
    }

    #[tokio::test]
    async fn a_live_parent_keeps_the_daemon_until_shutdown_is_asked() {
        static SEEN: AtomicU8 = AtomicU8::new(NOT_WATCHING);
        let probe = ParentProbe::current(None).expect("parent");
        let token = CancellationToken::new();
        let task = tokio::spawn(watch(Some(probe), token.clone(), FAST, &SEEN));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!task.is_finished(), "a live parent never triggers a drain");
        assert_eq!(SEEN.load(Ordering::SeqCst), ALIVE);
        token.cancel();
        task.await.unwrap();
    }
}
