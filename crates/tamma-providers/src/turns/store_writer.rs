//! The turns' writes to the store, made after the answer is given.
//!
//! An automatic approval is answered first and recorded after (the supervisor's ruling on g46):
//! the record is appended to a small journal file before the answer, then queued, and one thread
//! moves each queued record into the store, in order, and marks it done in the journal. A slow,
//! failing or blocked store never delays an answer.
//!
//! - **A process kill loses nothing.** The journal write is a plain write (no fsync): the OS
//!   keeps the page when the process dies, so records not yet in the store are replayed into it
//!   at the next start. Only an OS crash or a power loss can lose one.
//! - **A failed append is retried** with bounded backoff. One that still fails stays queued and is
//!   retried while the daemon runs; [`StoreWriter::pending`] and the failure hook report it. A
//!   store that panics is a failed append: the writer survives it.
//! - Everything the registry stores goes through the same queue, so the records keep their order,
//!   except a record that failed: it is retried later, after the records behind it.
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, Write as _};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::events::ProviderEvent;

/// One record for the store, as the journal keeps it: what the store keeps, nothing more.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreRecord {
    pub event_type: String,
    pub payload: Value,
    pub tags: Vec<(String, String)>,
}

impl From<ProviderEvent> for StoreRecord {
    fn from(e: ProviderEvent) -> Self {
        Self {
            event_type: e.event_type.to_owned(),
            payload: e.payload,
            tags: e.tags.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
        }
    }
}

/// Appends one record to the store; `Err` names why it did not.
pub type StoreAppend = Arc<dyn Fn(&StoreRecord) -> Result<(), String> + Send + Sync>;

/// Told when an append still fails after its retries: the error and how many records wait.
pub type StoreFailure = Arc<dyn Fn(&str, usize) + Send + Sync>;

/// How hard the writer tries.
#[derive(Debug, Clone)]
pub struct Retry {
    /// The waits between attempts at one record; one more attempt than waits.
    pub backoff: Vec<Duration>,
    /// How often records that failed are tried again.
    pub later: Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Self {
            backoff: [10, 50, 250, 1000]
                .into_iter()
                .map(Duration::from_millis)
                .collect(),
            later: Duration::from_secs(5),
        }
    }
}

/// The journal: records written before their answer, and which are in the store.
///
/// One JSON line per record (`{"s":<seq>,"r":<record>}`) and per record stored (`{"d":<seq>}`).
/// The file is the owner's only and emptied whenever every record in it is stored.
#[derive(Debug)]
pub struct Journal {
    file: Mutex<JournalFile>,
}

#[derive(Debug)]
struct JournalFile {
    file: File,
    path: PathBuf,
    next: u64,
    open: usize,
}

#[derive(Serialize, Deserialize)]
struct Line {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    r: Option<StoreRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    d: Option<u64>,
}

impl Journal {
    /// Opens the journal at `path` (made owner-only), returning the records a previous run
    /// journaled and never stored, in order. The file starts empty: the caller sends those
    /// records again.
    pub fn open(path: &Path) -> std::io::Result<(Self, Vec<StoreRecord>)> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            restrict(dir, true)?;
        }
        let mut left = Vec::<(u64, StoreRecord)>::new();
        if let Ok(old) = File::open(path) {
            for line in std::io::BufReader::new(old).lines() {
                // A line cut short by a kill mid-write is skipped.
                let Ok(line) = serde_json::from_str::<Line>(&line?) else {
                    continue;
                };
                match line {
                    Line {
                        s: Some(s),
                        r: Some(r),
                        ..
                    } => left.push((s, r)),
                    Line { d: Some(d), .. } => left.retain(|(s, _)| *s != d),
                    _ => {}
                }
            }
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(path)?;
        restrict(path, false)?;
        file.set_len(0)?;
        Ok((
            Self {
                file: Mutex::new(JournalFile {
                    file,
                    path: path.to_owned(),
                    next: 0,
                    open: 0,
                }),
            },
            left.into_iter().map(|(_, r)| r).collect(),
        ))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, JournalFile> {
        self.file.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Journals `record` before it is answered; its sequence number.
    fn append(&self, record: &StoreRecord) -> u64 {
        let mut j = self.lock();
        let seq = j.next;
        j.next += 1;
        j.open += 1;
        let line = Line {
            s: Some(seq),
            r: Some(record.clone()),
            d: None,
        };
        j.write(&line);
        seq
    }

    /// `seq` is in the store. Once every journaled record is, the file is emptied.
    fn done(&self, seq: u64) {
        let mut j = self.lock();
        j.open = j.open.saturating_sub(1);
        if j.open == 0 {
            if let Err(e) = j.file.set_len(0) {
                tracing::warn!(error = %e, path = %j.path.display(), "could not empty the approval journal");
            }
        } else {
            j.write(&Line {
                s: None,
                r: None,
                d: Some(seq),
            });
        }
    }
}

impl JournalFile {
    fn write(&mut self, line: &Line) {
        let mut bytes = serde_json::to_vec(line).unwrap_or_default();
        bytes.push(b'\n');
        if let Err(e) = self.file.write_all(&bytes) {
            tracing::warn!(error = %e, path = %self.path.display(), "could not write the approval journal");
        }
    }
}

/// Owner-only: the folder 0700, the file 0600 (unix; elsewhere the state root's own access).
fn restrict(path: &Path, dir: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if dir { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, dir);
    Ok(())
}

enum Write {
    Record(Option<u64>, StoreRecord),
    /// Answered, once every record sent before it has been tried, with how many still wait.
    Flush(mpsc::Sender<usize>),
}

/// Writes records to the store on a thread of its own, after their answers.
pub struct StoreWriter {
    tx: Mutex<mpsc::Sender<Write>>,
    journal: Option<Arc<Journal>>,
    pending: Arc<Mutex<usize>>,
}

impl std::fmt::Debug for StoreWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreWriter")
            .field("pending", &self.pending())
            .finish_non_exhaustive()
    }
}

impl StoreWriter {
    /// Starts the writer thread for `append`. With a journal, each record is journaled before
    /// [`Self::send`] returns. The thread ends once the writer is dropped and everything sent
    /// before has been tried.
    pub fn spawn(
        append: StoreAppend,
        journal: Option<Journal>,
        retry: Retry,
        on_failure: StoreFailure,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<Write>();
        let pending = Arc::new(Mutex::new(0usize));
        let shared = pending.clone();
        let journal = journal.map(Arc::new);
        let marks = journal.clone();
        std::thread::spawn(move || {
            let mut failed = VecDeque::<(Option<u64>, StoreRecord)>::new();
            let attempt = |record: &StoreRecord| -> Result<(), String> {
                match catch_unwind(AssertUnwindSafe(|| append(record))) {
                    Ok(result) => result,
                    Err(panic) => Err(panic
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_owned())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "the store panicked".to_owned())),
                }
            };
            let stored = |seq: Option<u64>| {
                if let (Some(seq), Some(journal)) = (seq, marks.as_ref()) {
                    journal.done(seq);
                }
            };
            let set_pending = |n: usize| *shared.lock().unwrap_or_else(|p| p.into_inner()) = n;
            // One more try at each record that failed, in order.
            let retry_failed = |failed: &mut VecDeque<(Option<u64>, StoreRecord)>| {
                failed.retain(|(seq, record)| match attempt(record) {
                    Ok(()) => {
                        stored(*seq);
                        false
                    }
                    Err(_) => true,
                });
                set_pending(failed.len());
            };
            loop {
                let next = if failed.is_empty() {
                    rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                } else {
                    rx.recv_timeout(retry.later)
                };
                match next {
                    Ok(Write::Record(seq, record)) => {
                        if !failed.is_empty() {
                            retry_failed(&mut failed);
                        }
                        let mut result = attempt(&record);
                        for wait in &retry.backoff {
                            if result.is_ok() {
                                break;
                            }
                            std::thread::sleep(*wait);
                            result = attempt(&record);
                        }
                        match result {
                            Ok(()) => stored(seq),
                            Err(error) => {
                                failed.push_back((seq, record));
                                set_pending(failed.len());
                                tracing::error!(%error, waiting = failed.len(), "a record could not be written to the store; it is kept and tried again");
                                on_failure(&error, failed.len());
                            }
                        }
                    }
                    Ok(Write::Flush(done)) => {
                        if !failed.is_empty() {
                            retry_failed(&mut failed);
                        }
                        let _ = done.send(failed.len());
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => retry_failed(&mut failed),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        Self {
            tx: Mutex::new(tx),
            journal,
            pending,
        }
    }

    /// Journals `event` and queues it; it does not wait for the store.
    pub fn send(&self, event: ProviderEvent) {
        self.send_record(StoreRecord::from(event));
    }

    /// [`Self::send`] for a record already in the journal's form.
    pub fn send_record(&self, record: StoreRecord) {
        let seq = self.journal.as_ref().map(|j| j.append(&record));
        let _ = self
            .tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(Write::Record(seq, record));
    }

    /// Waits until every record sent before has been tried; how many still wait for the store.
    pub fn flush(&self) -> usize {
        let (done, tried) = mpsc::channel();
        let sent = self
            .tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(Write::Flush(done))
            .is_ok();
        if sent {
            tried.recv().unwrap_or(0)
        } else {
            0
        }
    }

    /// How many records failed and wait to be tried again.
    pub fn pending(&self) -> usize {
        *self.pending.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn quick() -> Retry {
        Retry {
            backoff: vec![Duration::from_millis(1); 3],
            later: Duration::from_millis(20),
        }
    }

    fn quiet() -> StoreFailure {
        Arc::new(|_, _| {})
    }

    fn n(r: &StoreRecord) -> u64 {
        r.payload["n"].as_u64().unwrap()
    }

    fn event(n: u64) -> ProviderEvent {
        ProviderEvent::new("T", json!({ "n": n }))
    }

    #[test]
    fn events_are_written_in_order_and_a_flush_waits_for_them() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let sink = written.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                // The first write waits until the test lets it through.
                if n(r) == 0 {
                    let _ = gate.lock().unwrap().recv();
                }
                sink.lock().unwrap().push(n(r));
                Ok(())
            }),
            None,
            quick(),
            quiet(),
        );
        for i in 0..3 {
            writer.send(event(i));
        }
        // Sending did not wait for the blocked store.
        assert!(written.lock().unwrap().is_empty());
        release.send(()).unwrap();
        assert_eq!(writer.flush(), 0);
        assert_eq!(*written.lock().unwrap(), vec![0, 1, 2]);
    }

    /// One record that makes the store panic does not end the writer, and the records after
    /// it are written (#578 r2 review).
    #[test]
    fn a_store_that_panics_once_does_not_lose_every_record_after_it() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let sink = written.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                if n(r) == 0 {
                    panic!("the store failed on the first record");
                }
                sink.lock().unwrap().push(n(r));
                Ok(())
            }),
            None,
            quick(),
            quiet(),
        );
        for i in 0..3 {
            writer.send(event(i));
        }
        writer.flush();
        // A later record is still written.
        writer.send(event(3));
        writer.flush();
        assert_eq!(*written.lock().unwrap(), vec![1, 2, 3]);
        // The record that panicked is not dropped: it waits, and is reported.
        assert_eq!(writer.pending(), 1);
    }

    /// A store that fails for a moment: the append is tried again and lands.
    #[test]
    fn a_failed_append_is_tried_again_and_lands() {
        let tries = Arc::new(AtomicUsize::new(0));
        let written = Arc::new(Mutex::new(Vec::new()));
        let failures = Arc::new(AtomicUsize::new(0));
        let (t, w, f) = (tries.clone(), written.clone(), failures.clone());
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                if t.fetch_add(1, Ordering::SeqCst) < 2 {
                    return Err("database is locked".into());
                }
                w.lock().unwrap().push(n(r));
                Ok(())
            }),
            None,
            quick(),
            Arc::new(move |_, _| {
                f.fetch_add(1, Ordering::SeqCst);
            }),
        );
        writer.send(event(7));
        assert_eq!(writer.flush(), 0);
        assert_eq!(*written.lock().unwrap(), vec![7]);
        assert_eq!(tries.load(Ordering::SeqCst), 3);
        assert_eq!(failures.load(Ordering::SeqCst), 0, "nothing to report");
    }

    /// A store that keeps failing: the failure is reported with the count that waits, the
    /// record is kept, and it lands once the store takes it again.
    #[test]
    fn a_store_that_keeps_failing_is_reported_and_its_records_kept() {
        let down = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let written = Arc::new(Mutex::new(Vec::new()));
        let reported = Arc::new(Mutex::new(Vec::new()));
        let (d, w, r) = (down.clone(), written.clone(), reported.clone());
        let writer = StoreWriter::spawn(
            Arc::new(move |rec: &StoreRecord| {
                if d.load(Ordering::SeqCst) {
                    return Err("disk full".into());
                }
                w.lock().unwrap().push(n(rec));
                Ok(())
            }),
            None,
            quick(),
            Arc::new(move |error: &str, waiting| {
                r.lock().unwrap().push((error.to_owned(), waiting));
            }),
        );
        writer.send(event(1));
        writer.send(event(2));
        assert_eq!(writer.flush(), 2);
        assert_eq!(writer.pending(), 2);
        assert_eq!(
            *reported.lock().unwrap(),
            vec![("disk full".to_owned(), 1), ("disk full".to_owned(), 2)]
        );
        down.store(false, Ordering::SeqCst);
        // Tried again while the daemon runs, without another record to push it.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while writer.pending() > 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(writer.pending(), 0);
        assert_eq!(*written.lock().unwrap(), vec![1, 2]);
    }

    /// A record journaled but never stored (the process ended first) comes back when the
    /// journal is opened again; a stored one does not. The file is the owner's only.
    #[test]
    fn the_journal_gives_back_what_was_never_stored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal").join("approval-records.jsonl");
        let (journal, left) = Journal::open(&path).unwrap();
        assert!(left.is_empty());
        let stored = StoreRecord::from(event(1));
        let lost = StoreRecord::from(event(2));
        let s1 = journal.append(&stored);
        let _s2 = journal.append(&lost);
        journal.done(s1);
        drop(journal);
        let (journal, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![lost]);
        // Opened again, the file starts empty: the caller sends what came back.
        drop(journal);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
    }

    /// Once every journaled record is stored, the journal is emptied.
    #[test]
    fn the_journal_is_emptied_once_everything_is_stored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        let writer = StoreWriter::spawn(
            Arc::new(|_: &StoreRecord| Ok(())),
            Some(journal),
            quick(),
            quiet(),
        );
        writer.send(event(1));
        writer.send(event(2));
        assert_eq!(writer.flush(), 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }
}
