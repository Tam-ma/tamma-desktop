//! Long-lived children: a program Tamma starts for a run that keeps running after the call that
//! started it returns (a preview server, a browser, a check and what it starts). Each one is
//! recorded right after it starts, through [`started`], the only place a [`Spawned`] is built.
//! What records it is the run's own [`RecordSink`], installed for the run's thread with
//! [`recording`]; outside a run nothing records it, and the program's own guard still ends it.
//!
//! [`crate::process::Cmd::spawn_long_lived`] and
//! [`crate::process::Cmd::spawn_retrying_long_lived`] start a program and call [`started`]; a
//! program started another way (a sandboxed check, a browser on Windows) calls [`started`]
//! itself with the id the OS gave it. A ratchet test (`long_lived_spawns`) finds every place the
//! run's crates start a program and fails on one that does neither.

use std::cell::RefCell;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// What kind of program Tamma started. Only kinds Tamma starts today are here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LongLived {
    /// The app a screen check starts from the project's preview command.
    Preview,
    /// The headless browser a screen check drives.
    Browser,
    /// A project check (build, lint, test) and whatever it starts.
    TestRunner,
}

impl LongLived {
    pub const ALL: [LongLived; 3] = [Self::Preview, Self::Browser, Self::TestRunner];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Browser => "browser",
            Self::TestRunner => "test_runner",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

/// A long-lived child that has just started. Only [`started`] builds one, so a record always
/// comes from a program Tamma itself started.
#[derive(Debug, PartialEq, Eq)]
pub struct Spawned {
    pid: u32,
    group: bool,
    kind: LongLived,
}

impl Spawned {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Whether the program was started leading a process group of its own.
    pub fn group(&self) -> bool {
        self.group
    }

    pub fn kind(&self) -> LongLived {
        self.kind
    }
}

/// Records a long-lived child for a run. What it returns is held as long as the program runs;
/// dropping it says the program has ended.
pub trait RecordSink: Send + Sync {
    fn record(&self, spawned: &Spawned) -> Option<Box<dyn std::any::Any + Send>>;
}

/// The hold on a record: kept by whatever ends the program (its guard) and dropped after the
/// program has ended. Empty when nothing recorded it.
#[derive(Default)]
pub struct Recorded(Option<Box<dyn std::any::Any + Send>>);

impl Recorded {
    /// Whether a run recorded the program.
    pub fn is_recorded(&self) -> bool {
        self.0.is_some()
    }
}

impl std::fmt::Debug for Recorded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Recorded")
            .field(&self.is_recorded())
            .finish()
    }
}

thread_local! {
    static SINKS: RefCell<Vec<Arc<dyn RecordSink>>> = const { RefCell::new(Vec::new()) };
}

/// Runs `f` with `sink` recording every long-lived child `f` starts on this thread.
pub fn recording<R>(sink: Arc<dyn RecordSink>, f: impl FnOnce() -> R) -> R {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            SINKS.with(|s| s.borrow_mut().pop());
        }
    }
    SINKS.with(|s| s.borrow_mut().push(sink));
    let _pop = Pop;
    f()
}

/// A long-lived child of `kind` started with process id `pid` (`group`: leading a process
/// group of its own): recorded by the innermost [`recording`] sink of this thread, if any.
pub fn started(kind: LongLived, pid: u32, group: bool) -> Recorded {
    let Some(sink) = SINKS.with(|s| s.borrow().last().cloned()) else {
        return Recorded::default();
    };
    Recorded(sink.record(&Spawned { pid, group, kind }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Sink(Mutex<Vec<(u32, bool, LongLived)>>);

    impl RecordSink for Sink {
        fn record(&self, s: &Spawned) -> Option<Box<dyn std::any::Any + Send>> {
            self.0.lock().unwrap().push((s.pid(), s.group(), s.kind()));
            Some(Box::new(()))
        }
    }

    #[test]
    fn a_start_is_recorded_only_inside_a_run() {
        assert!(!started(LongLived::Preview, 42, true).is_recorded());
        let sink = Arc::new(Sink::default());
        let held = recording(sink.clone(), || started(LongLived::Browser, 43, false));
        assert!(held.is_recorded());
        assert_eq!(*sink.0.lock().unwrap(), [(43, false, LongLived::Browser)]);
        // The scope ended with `recording`.
        assert!(!started(LongLived::TestRunner, 44, true).is_recorded());
    }

    #[test]
    fn every_kind_reads_back_from_its_word() {
        for kind in LongLived::ALL {
            assert_eq!(LongLived::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::json!(kind.as_str())
            );
        }
        assert_eq!(LongLived::parse("daemon"), None);
    }
}
