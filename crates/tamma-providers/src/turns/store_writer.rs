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
//! - **A replay stores a record once.** Each record carries a receipt ([`CommandId`]) that the
//!   store keeps, so a record that reached the store before the kill but was not marked done
//!   is recognised when it is replayed.
//! - **The journal stays small and whole.** A line cut short (a kill or a full disk mid-write)
//!   is skipped, and every line starts on a line of its own. The file is rewritten atomically
//!   (a temporary file, fsync, rename) when it is opened and whenever its finished lines
//!   outweigh the open ones, and emptied once nothing is open.
//! - **A failed append is retried** with bounded backoff. One that still fails stays queued and is
//!   retried while the daemon runs; [`StoreWriter::pending`] and the failure hook report it. A
//!   store or a failure hook that panics does not end the writer.
//! - **A flush is bounded.** Once a flush waits, each record is tried once, with no backoff.
//!   Past [`FLUSH_DEADLINE`], the first failure ends it: what is left stays in the journal for
//!   the next start. A store that keeps taking records is not cut off.
//! - A journal that cannot be written does not hold up the answer (the owner's rule: a known
//!   action under the dial is never delayed); the failure hook and [`StoreWriter::journal_trouble`]
//!   say that a kill could now lose a record.
//! - Everything the registry stores goes through the same queue, so the records keep their order,
//!   except a record that failed: it is retried later, after the records behind it.
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::io::Write as _;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tamma_core::CommandId;

use crate::events::ProviderEvent;

/// How long a flush tries the records in front of it before a failure leaves the rest to the
/// journal.
pub const FLUSH_DEADLINE: Duration = Duration::from_secs(2);

/// Finished lines a journal holds before it may be rewritten without them (bytes).
const COMPACT_AT: usize = 8 * 1024;

/// One record for the store, as the journal keeps it: what the store keeps, nothing more.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreRecord {
    pub event_type: String,
    pub payload: Value,
    pub tags: Vec<(String, String)>,
    /// The record's receipt in the store, set by the writer before the record is journaled:
    /// the same record replayed is the same command, which the store keeps once.
    #[serde(skip)]
    pub receipt: Option<CommandId>,
}

impl From<ProviderEvent> for StoreRecord {
    fn from(e: ProviderEvent) -> Self {
        Self {
            event_type: e.event_type.to_owned(),
            payload: e.payload,
            tags: e.tags.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
            receipt: None,
        }
    }
}

impl StoreRecord {
    /// The record as JSON (what the journal and the receipt's digest read).
    pub fn to_value(&self) -> Value {
        let tags = self
            .tags
            .iter()
            .map(|(k, v)| Value::Array(vec![Value::String(k.clone()), Value::String(v.clone())]))
            .collect();
        let mut record = Map::new();
        record.insert("event_type".into(), Value::String(self.event_type.clone()));
        record.insert("payload".into(), self.payload.clone());
        record.insert("tags".into(), Value::Array(tags));
        Value::Object(record)
    }
}

/// Appends one record to the store; `Err` names why it did not.
pub type StoreAppend = Arc<dyn Fn(&StoreRecord) -> Result<(), String> + Send + Sync>;

/// Told when an append still fails after its retries, or the journal cannot be written: the
/// error and how many records wait.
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
/// One JSON line per record (`{"s":<seq>,"i":<receipt>,"r":<record>}`) and per record stored
/// (`{"d":<seq>}`). The file is the owner's only.
#[derive(Debug)]
pub struct Journal {
    file: Mutex<JournalFile>,
    /// What a previous run journaled and never stored, for the writer to store first.
    leftovers: Mutex<Vec<(u64, StoreRecord)>>,
}

#[derive(Debug)]
struct JournalFile {
    file: File,
    path: PathBuf,
    next: u64,
    /// The lines of the records not yet in the store, as written.
    open: BTreeMap<u64, Vec<u8>>,
    /// Bytes of the open lines, and of the lines no longer needed.
    live: usize,
    dead: usize,
    /// A turn's running record kept only in the journal (a read-only summary), by its key.
    provisional: HashMap<String, u64>,
}

#[derive(Deserialize)]
struct Line {
    #[serde(default)]
    s: Option<u64>,
    #[serde(default)]
    i: Option<String>,
    #[serde(default)]
    r: Option<StoreRecord>,
    #[serde(default)]
    d: Option<u64>,
}

fn entry_line(seq: u64, receipt: CommandId, record: &StoreRecord) -> Vec<u8> {
    let mut line = Map::new();
    line.insert("s".into(), Value::from(seq));
    line.insert("i".into(), Value::String(receipt.to_string()));
    line.insert("r".into(), record.to_value());
    let mut bytes = Value::Object(line).to_string().into_bytes();
    bytes.push(b'\n');
    bytes
}

fn done_line(seq: u64) -> Vec<u8> {
    let mut line = Map::new();
    line.insert("d".into(), Value::from(seq));
    let mut bytes = Value::Object(line).to_string().into_bytes();
    bytes.push(b'\n');
    bytes
}

/// The receipt of a line journaled without one (or with one that is not a receipt): derived
/// from the line itself, so the same line replayed twice is the same command.
fn derived_receipt(seq: u64, record: &StoreRecord) -> CommandId {
    let digest = Sha256::new()
        .chain_update(seq.to_be_bytes())
        .chain_update(record.to_value().to_string().as_bytes())
        .finalize();
    let mut millis = [0u8; 8];
    millis[2..].copy_from_slice(&digest[..6]);
    let mut rest = [0u8; 10];
    rest.copy_from_slice(&digest[6..16]);
    let uuid =
        uuid::Builder::from_unix_timestamp_millis(u64::from_be_bytes(millis), &rest).into_uuid();
    CommandId::from_uuid(uuid).expect("the builder makes a version 7 uuid")
}

/// Opens `path` for appending, owner-only.
fn open_append(path: &Path) -> std::io::Result<File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path)?;
    restrict(path, false)?;
    Ok(file)
}

/// Replaces `path` with `lines`, atomically: a temporary file beside it, fsynced, renamed over.
fn rewrite<'a>(path: &Path, lines: impl Iterator<Item = &'a Vec<u8>>) -> std::io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".tmp");
    let temp = path.with_file_name(name);
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temp)?;
    for line in lines {
        file.write_all(line)?;
    }
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)
}

impl Journal {
    /// Opens the journal at `path` (made owner-only), returning the records a previous run
    /// journaled and never stored, in order. They stay in the journal until the writer has
    /// stored them; the file is rewritten (atomically) without the lines that are done.
    pub fn open(path: &Path) -> std::io::Result<(Self, Vec<StoreRecord>)> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            restrict(dir, true)?;
        }
        let mut left = BTreeMap::<u64, (CommandId, StoreRecord)>::new();
        let mut next = 0;
        match std::fs::read(path) {
            Ok(bytes) => {
                for raw in bytes.split(|b| *b == b'\n') {
                    // A line cut short by a kill or a failed write is skipped, even one cut
                    // inside a character.
                    let Ok(text) = std::str::from_utf8(raw) else {
                        continue;
                    };
                    let Ok(line) = serde_json::from_str::<Line>(text) else {
                        continue;
                    };
                    match line {
                        Line {
                            s: Some(s),
                            r: Some(r),
                            i,
                            ..
                        } => {
                            next = next.max(s + 1);
                            let receipt = i
                                .and_then(|i| CommandId::parse(&i).ok())
                                .unwrap_or_else(|| derived_receipt(s, &r));
                            left.insert(s, (receipt, r));
                        }
                        Line { d: Some(d), .. } => {
                            next = next.max(d + 1);
                            left.remove(&d);
                        }
                        _ => {}
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let open: BTreeMap<u64, Vec<u8>> = left
            .iter()
            .map(|(s, (receipt, r))| (*s, entry_line(*s, *receipt, r)))
            .collect();
        rewrite(path, open.values())?;
        let file = open_append(path)?;
        let live = open.values().map(Vec::len).sum();
        let given: Vec<StoreRecord> = left.values().map(|(_, r)| r.clone()).collect();
        let leftovers = left
            .into_iter()
            .map(|(s, (receipt, mut r))| {
                r.receipt = Some(receipt);
                (s, r)
            })
            .collect();
        Ok((
            Self {
                file: Mutex::new(JournalFile {
                    file,
                    path: path.to_owned(),
                    next,
                    open,
                    live,
                    dead: 0,
                    provisional: HashMap::new(),
                }),
                leftovers: Mutex::new(leftovers),
            },
            given,
        ))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, JournalFile> {
        self.file.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Journals `record` under `receipt` before it is answered; its sequence number.
    fn add(&self, receipt: CommandId, record: &StoreRecord) -> Result<u64, String> {
        self.lock().add(receipt, record)
    }

    /// Journals `record` as the running record under `key`, in place of the one before it.
    fn provisional(
        &self,
        key: &str,
        receipt: CommandId,
        record: &StoreRecord,
    ) -> Result<(), String> {
        let mut j = self.lock();
        let seq = j.add(receipt, record)?;
        if let Some(old) = j.provisional.insert(key.to_owned(), seq) {
            j.retire(old);
        }
        Ok(())
    }

    /// The running record under `key` is no longer needed (its final record was journaled).
    fn settle(&self, key: &str) {
        let mut j = self.lock();
        if let Some(seq) = j.provisional.remove(key) {
            j.retire(seq);
        }
    }

    /// `seq` is in the store.
    fn done(&self, seq: u64) {
        self.lock().retire(seq);
    }

    fn take_leftovers(&self) -> Vec<(u64, StoreRecord)> {
        std::mem::take(&mut *self.leftovers.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// Journals `record` with a fresh receipt (tests).
    #[cfg(test)]
    fn append(&self, record: &StoreRecord) -> Option<u64> {
        self.add(CommandId::generate(), record).ok()
    }

    /// A journal over an already opened `file` (tests).
    #[cfg(test)]
    fn over(file: File, path: PathBuf) -> Self {
        Self {
            file: Mutex::new(JournalFile {
                file,
                path,
                next: 0,
                open: BTreeMap::new(),
                live: 0,
                dead: 0,
                provisional: HashMap::new(),
            }),
            leftovers: Mutex::default(),
        }
    }
}

impl JournalFile {
    /// Writes `line` on a line of its own: a fragment a failed write left is never joined to it.
    fn write(&mut self, line: &[u8]) -> std::io::Result<()> {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.push(b'\n');
        bytes.extend_from_slice(line);
        self.file.write_all(&bytes)
    }

    fn add(&mut self, receipt: CommandId, record: &StoreRecord) -> Result<u64, String> {
        let seq = self.next;
        self.next += 1;
        let line = entry_line(seq, receipt, record);
        self.write(&line).map_err(|e| e.to_string())?;
        self.live += line.len();
        self.open.insert(seq, line);
        Ok(seq)
    }

    /// `seq` is no longer needed. Once nothing is open the file is emptied; once the finished
    /// lines outweigh the open ones it is rewritten without them.
    fn retire(&mut self, seq: u64) {
        let Some(line) = self.open.remove(&seq) else {
            return;
        };
        self.live -= line.len();
        self.dead += line.len();
        self.provisional.retain(|_, s| *s != seq);
        if self.open.is_empty() {
            match self.file.set_len(0) {
                Ok(()) => self.dead = 0,
                Err(e) => {
                    tracing::warn!(error = %e, path = %self.path.display(), "could not empty the approval journal")
                }
            }
            return;
        }
        let done = done_line(seq);
        match self.write(&done) {
            Ok(()) => self.dead += done.len() + 1,
            // The record is stored; its line is replayed once more, and the store keeps it once.
            Err(e) => {
                tracing::warn!(error = %e, path = %self.path.display(), "could not mark a record done in the approval journal")
            }
        }
        if self.dead >= COMPACT_AT && self.dead > self.live {
            if let Err(e) = self.compact() {
                tracing::warn!(error = %e, path = %self.path.display(), "could not compact the approval journal");
            }
        }
    }

    /// Rewrites the file with the open lines only.
    fn compact(&mut self) -> std::io::Result<()> {
        rewrite(&self.path, self.open.values())?;
        self.file = open_append(&self.path)?;
        self.dead = 0;
        Ok(())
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

/// A record on its way to the store, and its journal line.
struct Entry {
    seq: Option<u64>,
    record: StoreRecord,
}

enum Write {
    Record(Entry),
    /// The journal could not be written: told to the failure hook.
    JournalFailed(String),
    /// Answered, once every record sent before it has been tried, with how many still wait.
    Flush(mpsc::Sender<usize>),
}

/// Writes records to the store on a thread of its own, after their answers.
pub struct StoreWriter {
    tx: Mutex<mpsc::Sender<Write>>,
    journal: Option<Arc<Journal>>,
    pending: Arc<Mutex<usize>>,
    journal_trouble: Mutex<Option<String>>,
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
    /// [`Self::send`] returns, and what a previous run left in it is stored first. The thread
    /// ends once the writer is dropped and everything sent before has been tried.
    pub fn spawn(
        append: StoreAppend,
        journal: Option<Journal>,
        retry: Retry,
        on_failure: StoreFailure,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<Write>();
        let journal = journal.map(Arc::new);
        for (seq, record) in journal.iter().flat_map(|j| j.take_leftovers()) {
            let _ = tx.send(Write::Record(Entry {
                seq: Some(seq),
                record,
            }));
        }
        let pending = Arc::new(Mutex::new(0usize));
        let worker = Worker {
            rx,
            inbox: VecDeque::new(),
            failed: VecDeque::new(),
            append,
            journal: journal.clone(),
            retry,
            on_failure,
            pending: pending.clone(),
            deadline: None,
            flush_failed: false,
        };
        std::thread::spawn(move || worker.run());
        Self {
            tx: Mutex::new(tx),
            journal,
            pending,
            journal_trouble: Mutex::default(),
        }
    }

    fn post(&self, write: Write) {
        let _ = self
            .tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(write);
    }

    /// The journal could not be written: kept for the health check until the daemon restarts,
    /// and told to the failure hook.
    fn trouble(&self, error: String) {
        tracing::error!(%error, "the approval journal could not be written; a process kill could lose a record");
        *self
            .journal_trouble
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(error.clone());
        self.post(Write::JournalFailed(error));
    }

    /// Journals `event` and queues it; it does not wait for the store.
    pub fn send(&self, event: ProviderEvent) {
        self.send_record(StoreRecord::from(event));
    }

    /// [`Self::send`] for a record already in the journal's form.
    pub fn send_record(&self, mut record: StoreRecord) {
        let receipt = *record.receipt.get_or_insert_with(CommandId::generate);
        let seq = match &self.journal {
            Some(journal) => match journal.add(receipt, &record) {
                Ok(seq) => Some(seq),
                Err(error) => {
                    self.trouble(error);
                    None
                }
            },
            None => None,
        };
        self.post(Write::Record(Entry { seq, record }));
    }

    /// Journals `event` as the running record under `key`, replacing the one before: it is
    /// stored only if the process ends before [`Self::settle`] (a turn's read-only summary,
    /// which is stored when the turn finishes). Without a journal it does nothing.
    pub fn provisional(&self, key: &str, event: ProviderEvent) {
        if let Some(journal) = &self.journal {
            let record = StoreRecord::from(event);
            if let Err(error) = journal.provisional(key, CommandId::generate(), &record) {
                self.trouble(error);
            }
        }
    }

    /// The running record under `key` is no longer needed: its final record was sent.
    pub fn settle(&self, key: &str) {
        if let Some(journal) = &self.journal {
            journal.settle(key);
        }
    }

    /// Waits until every record sent before has been tried, for at most about
    /// [`FLUSH_DEADLINE`]; how many still wait for the store (they stay in the journal).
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

    /// Why a journal write failed, once one has (until the daemon restarts).
    pub fn journal_trouble(&self) -> Option<String> {
        self.journal_trouble
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

/// The writer thread.
struct Worker {
    rx: mpsc::Receiver<Write>,
    /// Messages taken from the channel early (while looking for a flush), in order.
    inbox: VecDeque<Write>,
    failed: VecDeque<Entry>,
    append: StoreAppend,
    journal: Option<Arc<Journal>>,
    retry: Retry,
    on_failure: StoreFailure,
    pending: Arc<Mutex<usize>>,
    /// Set once a flush waits: until it is answered each record is tried once, with no backoff.
    deadline: Option<Instant>,
    /// An attempt failed while a flush waited: past the deadline, no more are made.
    flush_failed: bool,
}

impl Worker {
    fn run(mut self) {
        loop {
            while let Ok(write) = self.rx.try_recv() {
                self.take(write);
            }
            let Some(write) = self.inbox.pop_front() else {
                let next = if self.failed.is_empty() {
                    self.rx
                        .recv()
                        .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                } else {
                    self.rx.recv_timeout(self.retry.later)
                };
                match next {
                    Ok(write) => self.take(write),
                    Err(mpsc::RecvTimeoutError::Timeout) => self.retry_failed(),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                continue;
            };
            match write {
                Write::Record(entry) => self.store(entry),
                Write::JournalFailed(error) => self.report(&error),
                Write::Flush(done) => {
                    self.retry_failed();
                    let waiting = self.failed.len();
                    if waiting > 0 {
                        tracing::warn!(
                            waiting,
                            "records not yet in the store are left in the approval journal"
                        );
                    }
                    let _ = done.send(waiting);
                    if !self.inbox.iter().any(|w| matches!(w, Write::Flush(_))) {
                        self.deadline = None;
                        self.flush_failed = false;
                    }
                }
            }
        }
    }

    /// Queues `write`; a flush starts the deadline.
    fn take(&mut self, write: Write) {
        if matches!(write, Write::Flush(_)) && self.deadline.is_none() {
            self.deadline = Some(Instant::now() + FLUSH_DEADLINE);
        }
        self.inbox.push_back(write);
    }

    /// A flush waits, its deadline has passed and the store has failed during it: no more
    /// attempts until it is answered.
    fn giving_up(&self) -> bool {
        self.flush_failed && self.deadline.is_some_and(|d| Instant::now() >= d)
    }

    fn attempt(&mut self, record: &StoreRecord) -> Result<(), String> {
        let result = match catch_unwind(AssertUnwindSafe(|| (self.append)(record))) {
            Ok(result) => result,
            Err(panic) => Err(panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "the store panicked".to_owned())),
        };
        if result.is_err() && self.deadline.is_some() {
            self.flush_failed = true;
        }
        result
    }

    fn stored(&self, seq: Option<u64>) {
        if let (Some(seq), Some(journal)) = (seq, self.journal.as_ref()) {
            journal.done(seq);
        }
    }

    fn set_pending(&self) {
        *self.pending.lock().unwrap_or_else(|p| p.into_inner()) = self.failed.len();
    }

    /// Tells the failure hook; a hook that panics does not end the writer.
    fn report(&self, error: &str) {
        let waiting = self.failed.len();
        let hook = &self.on_failure;
        if catch_unwind(AssertUnwindSafe(|| hook(error, waiting))).is_err() {
            tracing::error!("the store failure hook panicked");
        }
    }

    /// Waits `wait` between two attempts; `true` when a flush (or the writer's end) cuts it.
    fn pause(&mut self, wait: Duration) -> bool {
        let until = Instant::now() + wait;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(write) => {
                    self.take(write);
                    if self.deadline.is_some() {
                        return true;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return false,
                Err(mpsc::RecvTimeoutError::Disconnected) => return true,
            }
        }
    }

    fn store(&mut self, entry: Entry) {
        if !self.failed.is_empty() {
            self.retry_failed();
        }
        if self.giving_up() {
            // Left for the next start: it is in the journal.
            self.failed.push_back(entry);
            self.set_pending();
            return;
        }
        let mut result = self.attempt(&entry.record);
        for wait in self.retry.backoff.clone() {
            if result.is_ok() || self.deadline.is_some() || self.pause(wait) {
                break;
            }
            result = self.attempt(&entry.record);
        }
        match result {
            Ok(()) => self.stored(entry.seq),
            Err(error) => {
                self.failed.push_back(entry);
                self.set_pending();
                tracing::error!(%error, waiting = self.failed.len(), "a record could not be written to the store; it is kept and tried again");
                self.report(&error);
            }
        }
    }

    /// One more try at each record that failed, in order, while the deadline allows.
    fn retry_failed(&mut self) {
        let mut left = VecDeque::new();
        while let Some(entry) = self.failed.pop_front() {
            if self.giving_up() {
                left.push_back(entry);
                continue;
            }
            match self.attempt(&entry.record) {
                Ok(()) => self.stored(entry.seq),
                Err(_) => left.push_back(entry),
            }
        }
        self.failed = left;
        self.set_pending();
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
        // No flush: a waiting flush tries each record once, with no backoff.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while written.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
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
        let s1 = journal.append(&stored).unwrap();
        let _s2 = journal.append(&lost).unwrap();
        journal.done(s1);
        drop(journal);
        let (journal, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![lost.clone()]);
        // Opened again, the file holds only the record never stored, until it is stored.
        drop(journal);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains(r#""n":2"#), "{text}");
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

    /// A store that fails slowly: past the deadline, the first failure ends the flush, and
    /// the records behind it are left untried (in the journal).
    #[test]
    fn a_flush_gives_up_after_the_deadline_once_the_store_fails() {
        let tries = Arc::new(AtomicUsize::new(0));
        let t = tries.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |_: &StoreRecord| {
                t.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(FLUSH_DEADLINE * 3 / 4);
                Err("database is locked".into())
            }),
            None,
            Retry {
                backoff: Vec::new(),
                later: Duration::from_secs(60),
            },
            quiet(),
        );
        for i in 0..4 {
            writer.send(event(i));
        }
        assert_eq!(writer.flush(), 4);
        // Failures take it past the deadline: the records behind are not tried. (Two attempts
        // when the flush is seen before the first, three when the first attempt starts before
        // it; every record tried once would be four or more.)
        let tries = tries.load(Ordering::SeqCst);
        assert!((2..=3).contains(&tries), "{tries} attempts");
    }

    /// A store that keeps taking records is not cut off by the deadline.
    #[test]
    fn a_flush_does_not_cut_off_a_store_that_keeps_taking_records() {
        let written = Arc::new(AtomicUsize::new(0));
        let w = written.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |_: &StoreRecord| {
                std::thread::sleep(Duration::from_millis(25));
                w.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
            None,
            quick(),
            quiet(),
        );
        let records = (FLUSH_DEADLINE.as_millis() / 25 + 20) as u64;
        for i in 0..records {
            writer.send(event(i));
        }
        assert_eq!(writer.flush(), 0);
        assert_eq!(written.load(Ordering::SeqCst) as u64, records);
    }

    /// A writer dropped while it backs off a failing record stops: no more attempts are made
    /// (the record stays in the journal) and the thread ends.
    #[test]
    fn a_dropped_writer_stops_backing_off() {
        let alive = Arc::new(());
        let held = alive.clone();
        let tries = Arc::new(AtomicUsize::new(0));
        let t = tries.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |_: &StoreRecord| {
                let _ = &held;
                t.fetch_add(1, Ordering::SeqCst);
                Err("down".into())
            }),
            None,
            Retry {
                backoff: vec![Duration::from_secs(30); 3],
                later: Duration::from_secs(60),
            },
            quiet(),
        );
        writer.send(event(1));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while tries.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(writer);
        while Arc::strong_count(&alive) > 1 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(Arc::strong_count(&alive), 1, "the writer thread still runs");
        assert_eq!(
            tries.load(Ordering::SeqCst),
            1,
            "attempts after the writer was dropped"
        );
    }

    /// A running record replaces the one before it under its key, is not sent to the store,
    /// comes back after a kill (the latest only), and is gone once settled.
    #[test]
    fn a_running_record_is_kept_only_in_the_journal_until_settled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let stored = Arc::new(AtomicUsize::new(0));
        let s = stored.clone();
        let writer = |journal| {
            let s = s.clone();
            StoreWriter::spawn(
                Arc::new(move |_: &StoreRecord| {
                    s.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }),
                Some(journal),
                quick(),
                quiet(),
            )
        };
        let (journal, _) = Journal::open(&path).unwrap();
        let w = writer(journal);
        w.provisional("turn/read", event(1));
        w.provisional("turn/read", event(2));
        assert_eq!(w.flush(), 0);
        assert_eq!(
            stored.load(Ordering::SeqCst),
            0,
            "a running record is not stored"
        );
        drop(w);
        // Killed here: the next start gets the latest running record only.
        let (journal, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![StoreRecord::from(event(2))]);
        drop(journal);
        // Not killed: the final record is sent, and the running one settled.
        std::fs::write(&path, "").unwrap();
        let (journal, _) = Journal::open(&path).unwrap();
        let w = writer(journal);
        w.provisional("turn/read", event(3));
        w.send(event(4));
        w.settle("turn/read");
        assert_eq!(w.flush(), 0);
        drop(w);
        let (_, left) = Journal::open(&path).unwrap();
        assert!(left.is_empty(), "{left:?}");
    }
}

/// Review round 3 of #578: what the journal and the writer do when the world is not kind.
#[cfg(test)]
mod review_r3 {
    use super::*;
    use serde_json::json;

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

    fn rec(n: u64) -> StoreRecord {
        StoreRecord::from(event(n))
    }

    /// F1. A write cut inside a multi-byte character (the approval cards are written in Arabic
    /// too) leaves a last line that is not UTF-8. `BufRead::lines` returns `Err` for it and
    /// `open` propagates it with `?`: the whole journal fails to open, the registry runs with no
    /// journal at all, and the records before the torn line are never replayed.
    #[test]
    fn f1_a_line_cut_inside_a_multibyte_character_does_not_fail_the_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        let kept = StoreRecord::from(ProviderEvent::new("T", json!({"text": "ok"})));
        let torn = StoreRecord::from(ProviderEvent::new("T", json!({"text": "موافق"})));
        journal.append(&kept);
        journal.append(&torn);
        drop(journal);
        let bytes = std::fs::read(&path).unwrap();
        let first_end = bytes.iter().position(|b| *b == b'\n').unwrap() + 1;
        let second = &bytes[first_end..];
        // Cut after the lead byte of the first Arabic letter.
        let cut = second.iter().position(|b| *b >= 0x80).unwrap() + 1;
        std::fs::write(&path, [&bytes[..first_end], &second[..cut]].concat()).unwrap();
        let (_, left) =
            Journal::open(&path).expect("a torn last line is skipped; it must not fail the open");
        assert_eq!(left, vec![kept]);
    }

    /// F2. A write that failed half way (disk full) leaves a fragment with no newline. The next
    /// record is appended right behind it, so the two are one unreadable line and the second
    /// record, which was journaled whole, is not replayed.
    #[test]
    fn f2_a_record_journaled_after_a_torn_fragment_is_still_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        journal.append(&rec(1));
        let len = std::fs::metadata(&path).unwrap().len();
        // The first line is now half written.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(len / 2)
            .unwrap();
        journal.append(&rec(2));
        drop(journal);
        let (_, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![rec(2)], "record 2 was journaled whole");
    }

    /// F4. `open` empties the file before the caller has sent what it returned to the journal
    /// again. A kill in between (or a failed second write) loses every record the first kill
    /// had kept.
    #[test]
    fn f4_opening_the_journal_does_not_discard_what_was_never_stored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        journal.append(&rec(1));
        drop(journal);
        let (opened, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![rec(1)]);
        // Killed here: nothing was sent again.
        drop(opened);
        let (_, again) = Journal::open(&path).unwrap();
        assert_eq!(again, vec![rec(1)], "record 1 was never stored");
    }

    /// F5. One record the store never takes (it is invalid, say) keeps the journal's open count
    /// above zero for the daemon's life, so the file is never emptied: every other record adds a
    /// line and a done line, for ever. Nothing compacts it.
    #[test]
    fn f5_a_record_the_store_never_takes_does_not_make_the_journal_grow_for_ever() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        let writer = StoreWriter::spawn(
            Arc::new(|r: &StoreRecord| {
                if n(r) == 0 {
                    Err("invalid event".into())
                } else {
                    Ok(())
                }
            }),
            Some(journal),
            quick(),
            quiet(),
        );
        writer.send(event(0));
        for i in 1..=2000 {
            writer.send(event(i));
        }
        assert_eq!(writer.flush(), 1);
        let bytes = std::fs::metadata(&path).unwrap().len();
        assert!(
            bytes < 16 * 1024,
            "the journal holds {bytes} bytes for the one record that waits"
        );
    }

    /// F6. A journal whose write fails (disk full, a revoked folder) is only a log line: the
    /// answer goes out, and nothing the person or `daemon.health.check` can see says the
    /// kill-safety is gone.
    #[test]
    fn f6_a_journal_that_cannot_be_written_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        std::fs::write(&path, "").unwrap();
        // A file opened read-only: every write to it fails.
        let journal = Journal::over(File::open(&path).unwrap(), path.clone());
        let reported = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = reported.clone();
        let writer = StoreWriter::spawn(
            Arc::new(|_: &StoreRecord| Ok(())),
            Some(journal),
            quick(),
            Arc::new(move |error: &str, _| sink.lock().unwrap().push(error.to_owned())),
        );
        writer.send(event(1));
        writer.flush();
        assert!(
            !reported.lock().unwrap().is_empty(),
            "a record was answered with no journal line and nobody was told"
        );
    }

    /// F7. With the store down, a flush waits out the whole backoff of every record queued in
    /// front of it (1.31 s each with the defaults), so the daemon's shutdown takes the queue's
    /// length times that. A flush should try each record once.
    #[test]
    fn f7_a_flush_with_the_store_down_does_not_wait_out_every_records_backoff() {
        let retry = Retry {
            backoff: vec![Duration::from_millis(200); 2],
            later: Duration::from_secs(60),
        };
        let writer = StoreWriter::spawn(
            Arc::new(|_: &StoreRecord| Err("down".into())),
            None,
            retry,
            quiet(),
        );
        for i in 0..5 {
            writer.send(event(i));
        }
        let started = std::time::Instant::now();
        assert_eq!(writer.flush(), 5);
        let took = started.elapsed();
        assert!(
            took < Duration::from_millis(1000),
            "5 queued records, the store down: flush took {took:?}"
        );
    }

    /// F8. Only the store's append is inside `catch_unwind`. A panic in the failure hook (it
    /// pushes to every running turn and their listeners) ends the writer thread: records are
    /// still journaled but never stored, `pending()` stays 0 and `flush()` answers 0.
    #[test]
    fn f8_a_panic_in_the_failure_hook_does_not_end_the_writer() {
        let written = Arc::new(Mutex::new(Vec::new()));
        let sink = written.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                if n(r) == 0 {
                    return Err("busy".into());
                }
                sink.lock().unwrap().push(n(r));
                Ok(())
            }),
            None,
            quick(),
            Arc::new(|_, _| panic!("a listener panicked")),
        );
        writer.send(event(0));
        writer.flush();
        writer.send(event(1));
        writer.flush();
        assert_eq!(*written.lock().unwrap(), vec![1]);
    }
}

#[cfg(test)]
mod review_r4 {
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

    fn event(n: u64) -> ProviderEvent {
        ProviderEvent::new("T", json!({ "n": n }))
    }

    /// R4-3. One append that does not return (the store's lock is held by something else, a
    /// stuck disk) holds `flush` for as long as it hangs: `flush` waits on the worker with no
    /// time limit, and the deadline is only read between attempts. The daemon's shutdown
    /// (`close_store`) and every turn's `finish` call `flush`, so they hang with it. The
    /// shepherd's call: a flush of about 2 s, after which what is left stays in the journal.
    #[test]
    fn r4_3_a_flush_returns_within_its_deadline_when_one_append_hangs() {
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let writer = StoreWriter::spawn(
            Arc::new(move |_: &StoreRecord| {
                // Returns only when the test lets go (or after 10 s, so a failing run ends).
                let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(10));
                Ok(())
            }),
            None,
            quick(),
            quiet(),
        );
        writer.send(event(0));
        let started = Instant::now();
        writer.flush();
        let took = started.elapsed();
        drop(release);
        assert!(
            took < FLUSH_DEADLINE + Duration::from_secs(1),
            "one hung append, FLUSH_DEADLINE is {FLUSH_DEADLINE:?}: flush took {took:?}"
        );
    }

    /// R4-4. A store that succeeds but slowly (a busy disk: 1 s per record, a queue of 6 in
    /// front of the flush) is never given up on: the deadline only ends a flush after a
    /// failure (`flush_failed`), so the flush takes queue length x latency, with no upper
    /// bound. The shepherd's call is a deadline of about 2 s after which records are left in
    /// the journal. (F13's backlog is 3000 records at the store's normal speed: a rule that
    /// stops at the first attempt slower than the deadline allows leaves it alone.) This
    /// conflicts with the author's own test
    /// `a_flush_does_not_cut_off_a_store_that_keeps_taking_records`, whose records take 25 ms.
    #[test]
    fn r4_4_a_flush_stops_waiting_for_a_store_that_is_only_slow() {
        let written = Arc::new(AtomicUsize::new(0));
        let w = written.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |_: &StoreRecord| {
                std::thread::sleep(Duration::from_secs(1));
                w.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }),
            None,
            quick(),
            quiet(),
        );
        for i in 0..6 {
            writer.send(event(i));
        }
        let started = Instant::now();
        let left = writer.flush();
        let took = started.elapsed();
        assert!(
            took < FLUSH_DEADLINE + Duration::from_millis(1500),
            "6 records at 1 s each, FLUSH_DEADLINE is {FLUSH_DEADLINE:?}: flush took {took:?}"
        );
        assert!(left > 0, "nothing was left for the journal: {left}");
    }

    /// R4-5. `open` rewrites the journal (a temporary file beside it, then a rename) before
    /// anything is replayed. When the temporary file cannot be written (a full disk, a quota;
    /// a directory stands in for it here so the test is exact) `open` fails as a whole: the
    /// records it had already read, which were journaled and never stored, are not replayed
    /// in this run, there is no journal in this run, and the only thing the health check says
    /// is that records are "not journaled", not that a previous run's records wait. The
    /// rewrite is only a tidy-up; the file it was going to replace is intact and can still be
    /// appended to.
    #[test]
    fn r4_5_a_journal_whose_rewrite_fails_still_replays_what_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        let record = StoreRecord::from(event(1));
        journal.append(&record);
        drop(journal);
        std::fs::create_dir(dir.path().join("j.jsonl.tmp")).unwrap();
        let (_, left) = Journal::open(&path)
            .expect("the records a previous run left are replayed even when the tidy-up fails");
        assert_eq!(left, vec![record]);
    }
}
