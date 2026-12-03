//! Ties a daemon Tamma Desktop launched (`--desktop-child`) to the app that launched it.
//!
//! The app hands the daemon its per-launch user-session secret over stdin and then closes the
//! pipe, so nothing else tells the daemon the app is gone. Without this watch a daemon outlives
//! a crashed or force-quit app, keeps the state root lock, and the next app can only attach to it
//! without a user session. The watch records the parent process at startup and polls it:
//!
//! * Unix: the parent pid changes once the parent exits (the daemon is re-parented to `init` or
//!   `launchd`). A daemon that already has pid 1 as its parent was orphaned before it looked.
//! * Windows: the parent pid from a process snapshot, checked by its creation time so a recycled
//!   pid is never mistaken for the app.
//!
//! When the parent is gone the daemon drains exactly as for `daemon.shutdown`: live turns end,
//! committed events are flushed, the lock is released. In-flight thread attempts are sealed
//! `interrupted` and re-queued by the next daemon's restart recovery, so no work is lost. The
//! watch never runs for a daemon started from the command line or for unattended use.

use std::time::Duration;

use tokio_util::sync::CancellationToken;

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
    /// Records the current parent. `None` when the parent is already gone (or, on Windows,
    /// cannot be identified), which callers treat as "the app is gone".
    pub fn current() -> Option<Self> {
        #[cfg(unix)]
        {
            let pid = std::os::unix::process::parent_id();
            (pid > 1).then_some(ParentProbe { pid })
        }
        #[cfg(windows)]
        {
            use crate::ipc::win_peer::{process_creation_time, try_process_parents};
            let me = std::process::id();
            let parents = (0..5).find_map(|_| try_process_parents().ok())?;
            let pid = *parents.get(&me)?;
            let created = process_creation_time(pid)?;
            // A real parent cannot have been created after its child.
            let mine = process_creation_time(me)?;
            (created <= mine).then_some(ParentProbe { pid, created })
        }
        #[cfg(not(any(unix, windows)))]
        {
            None
        }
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
            crate::ipc::win_peer::process_creation_time(self.pid) == Some(self.created)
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

/// Cancels `shutdown` (a graceful drain) once the process that launched this daemon exits.
/// Ends quietly when `shutdown` is cancelled for any other reason.
pub fn spawn(shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
    let probe = ParentProbe::current();
    tokio::spawn(watch(probe, shutdown, POLL_INTERVAL))
}

async fn watch(probe: Option<ParentProbe>, shutdown: CancellationToken, interval: Duration) {
    let Some(probe) = probe else {
        tracing::warn!("Tamma Desktop exited before its background service started; stopping");
        shutdown.cancel();
        return;
    };
    tracing::info!(
        parent = probe.pid(),
        "watching the app that launched this service"
    );
    tokio::select! {
        () = parent_gone(|| probe.alive(), interval) => {
            tracing::warn!("Tamma Desktop is gone; stopping its background service");
            shutdown.cancel();
        }
        () = shutdown.cancelled() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    const FAST: Duration = Duration::from_millis(5);

    #[test]
    fn the_test_runner_is_a_live_parent() {
        let probe = ParentProbe::current().expect("the test runner has a parent");
        assert!(probe.alive());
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
        watch(None, token.clone(), FAST).await;
        assert!(token.is_cancelled());
    }

    #[tokio::test]
    async fn a_live_parent_keeps_the_daemon_until_shutdown_is_asked() {
        let probe = ParentProbe::current().expect("parent");
        let token = CancellationToken::new();
        let task = tokio::spawn(watch(Some(probe), token.clone(), FAST));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!task.is_finished(), "a live parent never triggers a drain");
        token.cancel();
        task.await.unwrap();
    }
}
