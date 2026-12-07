//! The file descriptors this process may have open, and the share of them its local listeners
//! may hold together.
//!
//! Anything on this computer may open connections to a loopback listener as fast as it likes,
//! and every connection a listener holds is a descriptor. macOS starts a process with a soft
//! limit of 256, under what one listener's queue could hold. So the daemon raises the soft limit
//! at start ([`open_files`]), and every listener (the screen check's preview server, a sign-in's
//! callback, GitHub's connect callback, the mobile gateway) takes a [`Permit`] from one shared
//! [`Budget`] for each connection it holds: a quarter of the limit, so a flood on any of them,
//! or all of them at once, leaves the rest of the daemon its files.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// The soft limit asked for at start, when the hard limit allows it. macOS refuses a soft limit
/// above `OPEN_MAX` (10240) however high the hard limit is.
pub const OPEN_FILES_WANTED: u64 = 10240;

/// The most connections the listeners may hold together, however high the limit.
pub const MAX_LISTENER_BUDGET: usize = 4096;

/// Connections held at once by every listener sharing it. A [`Permit`] is one of them, given
/// back when it is dropped.
#[derive(Debug)]
pub struct Budget {
    limit: usize,
    used: AtomicUsize,
}

/// One connection's place in a [`Budget`], given back when dropped.
#[derive(Debug)]
pub struct Permit(Arc<Budget>);

impl Budget {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            used: AtomicUsize::new(0),
        })
    }

    /// A place for one more connection, or `None` with every place taken.
    pub fn try_take(self: &Arc<Self>) -> Option<Permit> {
        let mut used = self.used.load(Ordering::Acquire);
        while used < self.limit {
            match self.used.compare_exchange_weak(
                used,
                used + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Permit(self.clone())),
                Err(actual) => used = actual,
            }
        }
        None
    }

    /// Places taken now.
    pub fn in_use(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }

    pub fn limit(&self) -> usize {
        self.limit
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.used.fetch_sub(1, Ordering::AcqRel);
    }
}

/// The listeners' share of `open_files`: a quarter, at most [`MAX_LISTENER_BUDGET`].
pub fn listener_share(open_files: u64) -> usize {
    usize::try_from(open_files / 4)
        .unwrap_or(usize::MAX)
        .min(MAX_LISTENER_BUDGET)
}

/// The soft limit to ask for given the current soft and hard limits (`None`: unlimited): up to
/// [`OPEN_FILES_WANTED`] if the hard limit allows, and never lower than it is.
pub fn soft_limit_wanted(soft: u64, hard: Option<u64>) -> u64 {
    soft.max(hard.map_or(OPEN_FILES_WANTED, |hard| hard.min(OPEN_FILES_WANTED)))
}

/// The process's soft limit on open files, raised once (on first call) toward
/// [`OPEN_FILES_WANTED`]. If the system refuses, the limit it had.
pub fn open_files() -> u64 {
    static OPEN_FILES: OnceLock<u64> = OnceLock::new();
    *OPEN_FILES.get_or_init(raise_soft_limit)
}

/// The budget every listener in this process shares: [`listener_share`] of [`open_files`].
pub fn listeners() -> &'static Arc<Budget> {
    static LISTENERS: OnceLock<Arc<Budget>> = OnceLock::new();
    LISTENERS.get_or_init(|| Budget::new(listener_share(open_files())))
}

#[cfg(unix)]
fn raise_soft_limit() -> u64 {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
    let now = getrlimit(Resource::Nofile);
    // `None` is unlimited.
    let soft = now.current.unwrap_or(u64::MAX);
    let wanted = soft_limit_wanted(soft, now.maximum);
    if wanted == soft {
        return soft;
    }
    let raised = Rlimit {
        current: Some(wanted),
        maximum: now.maximum,
    };
    match setrlimit(Resource::Nofile, raised) {
        Ok(()) => wanted,
        Err(_) => soft,
    }
}

/// Windows has no per-process soft limit on sockets to raise.
#[cfg(not(unix))]
fn raise_soft_limit() -> u64 {
    OPEN_FILES_WANTED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_budget_gives_as_many_places_as_its_limit_and_takes_them_back_when_dropped() {
        let budget = Budget::new(2);
        let a = budget.try_take().expect("first place");
        let _b = budget.try_take().expect("second place");
        assert!(budget.try_take().is_none(), "a third place was given");
        assert_eq!(budget.in_use(), 2);
        drop(a);
        assert_eq!(budget.in_use(), 1);
        assert!(
            budget.try_take().is_some(),
            "a place given back was not given again"
        );
    }

    #[test]
    fn the_listeners_get_a_quarter_of_the_limit_up_to_a_ceiling() {
        assert_eq!(listener_share(256), 64);
        assert_eq!(listener_share(10240), 2560);
        assert_eq!(listener_share(1 << 20), MAX_LISTENER_BUDGET);
    }

    #[test]
    fn the_soft_limit_is_raised_as_far_as_the_hard_limit_allows_and_never_lowered() {
        assert_eq!(soft_limit_wanted(256, None), OPEN_FILES_WANTED);
        assert_eq!(soft_limit_wanted(256, Some(1 << 20)), OPEN_FILES_WANTED);
        assert_eq!(soft_limit_wanted(256, Some(4096)), 4096);
        assert_eq!(soft_limit_wanted(256, Some(256)), 256);
        assert_eq!(soft_limit_wanted(1 << 20, None), 1 << 20);
    }

    #[cfg(unix)]
    #[test]
    fn the_limit_in_force_is_the_one_recorded() {
        let recorded = open_files();
        let now = rustix::process::getrlimit(rustix::process::Resource::Nofile);
        assert_eq!(now.current.unwrap_or(u64::MAX), recorded);
        assert_eq!(listeners().limit(), listener_share(recorded));
    }
}
