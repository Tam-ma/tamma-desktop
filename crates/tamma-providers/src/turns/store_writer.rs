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
//!   (a temporary file, fsync, rename) when it is opened and, on the writer thread, whenever
//!   its finished lines outweigh the open ones; it is emptied once nothing is open. An answer
//!   only ever appends a line: it never waits on an fsync or a rewrite.
//! - **A failed append is retried** with bounded backoff. One that still fails stays queued and is
//!   tried again every [`Retry::later`] and at every flush (once each), never before each new
//!   record; [`StoreWriter::pending`] and the failure hook report it. A store or a failure hook
//!   that panics does not end the writer.
//! - **A flush is bounded.** Once a flush waits, each record is tried once, with no backoff,
//!   until [`FLUSH_DEADLINE`]; the caller waits a little longer at most, even for an append that
//!   hangs. What is left stays in the journal: the writer keeps trying it, and the next start
//!   replays it. [`StoreWriter::close`], the daemon's last flush, then stops the writer, so it
//!   never writes to a closed store.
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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tamma_core::CommandId;

use crate::events::ProviderEvent;

/// How long a flush tries the records in front of it before it leaves the rest to the
/// journal.
pub const FLUSH_DEADLINE: Duration = Duration::from_secs(2);

/// Finished lines a journal holds before it may be rewritten without them (bytes).
const COMPACT_AT: usize = 8 * 1024;

/// How many finished running records the journal remembers (to drop one journaled late); past
/// it, the oldest is forgotten. A late running record comes within a turn's last moments.
const FINISHED_KEPT: usize = 1024;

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
/// One JSON line per record (`{"s":<seq>,"i":<receipt>,"r":<record>}`, with `"x":<seq>` when it
/// replaces a running record) and per record stored (`{"d":<seq>}`). The file is the owner's
/// only.
///
/// The answering threads only append plain lines to it. Rewriting it (a temporary file,
/// fsync, rename) happens when it is opened and on the writer thread, never on an answer's way.
#[derive(Debug)]
pub struct Journal {
    file: Mutex<JournalFile>,
    /// What a previous run journaled and never stored, for the writer to store first.
    leftovers: Mutex<Vec<(u64, StoreRecord)>>,
    /// Why opening could not tidy the file (it is still used as it was), for the writer to
    /// report.
    trouble: Mutex<Option<String>>,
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
    provisional: HashMap<String, Running>,
    /// The keys marked [`Running::Finished`], oldest first, at most [`FINISHED_KEPT`].
    finished: VecDeque<String>,
}

/// The running record under one key.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Running {
    /// Its line, and its rank (a running count: a lower one never replaces a higher one).
    At { seq: u64, rank: u64 },
    /// Its final record was sent: a running record journaled late is not kept.
    Finished,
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
    x: Option<u64>,
    #[serde(default)]
    d: Option<u64>,
}

fn entry_line(
    seq: u64,
    receipt: CommandId,
    record: &StoreRecord,
    replaces: Option<u64>,
) -> Vec<u8> {
    let mut line = Map::new();
    line.insert("s".into(), Value::from(seq));
    line.insert("i".into(), Value::String(receipt.to_string()));
    line.insert("r".into(), record.to_value());
    if let Some(replaced) = replaces {
        line.insert("x".into(), Value::from(replaced));
    }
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

/// The temporary file a rewrite of `path` writes, opened (new, owner-only) for appending.
fn temp_for(path: &Path) -> std::io::Result<(PathBuf, File)> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".tmp");
    let temp = path.with_file_name(name);
    match std::fs::remove_file(&temp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(&temp)?;
    Ok((temp, file))
}

/// Writes `lines` to a new temporary file beside `path` and fsyncs it.
fn write_temp<'a>(
    path: &Path,
    lines: impl Iterator<Item = &'a Vec<u8>>,
) -> std::io::Result<(PathBuf, File)> {
    let (temp, mut file) = temp_for(path)?;
    for line in lines {
        file.write_all(line)?;
    }
    file.sync_all()?;
    Ok((temp, file))
}

impl Journal {
    /// Opens the journal at `path` (made owner-only), returning the records a previous run
    /// journaled and never stored, in order. They stay in the journal until the writer has
    /// stored them. The file is rewritten (atomically) without the lines that are done; when
    /// that fails, the records are still returned and replayed, the file is appended to as it
    /// is, and the writer reports why.
    ///
    /// The records are returned (not just counted) so a caller, and the tests, can see what
    /// will be replayed; the writer replays its own copies, which carry their receipts.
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
                            x,
                            ..
                        } => {
                            next = next.max(s + 1);
                            let receipt = i
                                .and_then(|i| CommandId::parse(&i).ok())
                                .unwrap_or_else(|| derived_receipt(s, &r));
                            if let Some(replaced) = x {
                                left.remove(&replaced);
                            }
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
            .map(|(s, (receipt, r))| (*s, entry_line(*s, *receipt, r, None)))
            .collect();
        let (file, trouble) = match write_temp(path, open.values())
            .and_then(|(temp, file)| std::fs::rename(&temp, path).map(|()| file))
        {
            Ok(file) => {
                restrict(path, false)?;
                (file, None)
            }
            Err(e) => (
                open_append(path)?,
                Some(format!(
                    "could not rewrite the approval journal ({e}); it is used as it was"
                )),
            ),
        };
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
                    finished: VecDeque::new(),
                }),
                leftovers: Mutex::new(leftovers),
                trouble: Mutex::new(trouble),
            },
            given,
        ))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, JournalFile> {
        self.file.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Journals `record` under `receipt` before it is answered; its sequence number.
    fn add(&self, receipt: CommandId, record: &StoreRecord) -> Result<u64, String> {
        self.lock().add(receipt, record, None)
    }

    /// Journals `record` under `receipt`, replacing the running record under `key` in the same
    /// line: a kill after it replays the record, never both.
    fn add_replacing(
        &self,
        key: &str,
        receipt: CommandId,
        record: &StoreRecord,
    ) -> Result<u64, String> {
        let mut j = self.lock();
        let replaced = match j.provisional.get(key) {
            Some(Running::At { seq, .. }) => Some(*seq),
            _ => None,
        };
        let seq = j.add(receipt, record, replaced)?;
        if j.provisional.insert(key.to_owned(), Running::Finished) != Some(Running::Finished) {
            j.finished.push_back(key.to_owned());
            if j.finished.len() > FINISHED_KEPT {
                if let Some(oldest) = j.finished.pop_front() {
                    j.provisional.remove(&oldest);
                }
            }
        }
        if let Some(old) = replaced {
            j.forget(old);
        }
        Ok(seq)
    }

    /// Journals `record` as the running record under `key`, in place of the one before it,
    /// unless the one before has a higher `rank` or the final record was sent (it was
    /// journaled late).
    fn provisional(
        &self,
        key: &str,
        rank: u64,
        receipt: CommandId,
        record: &StoreRecord,
    ) -> Result<(), String> {
        let mut j = self.lock();
        let before = j.provisional.get(key).copied();
        match before {
            Some(Running::Finished) => return Ok(()),
            Some(Running::At { rank: held, .. }) if held > rank => return Ok(()),
            _ => {}
        }
        let seq = j.add(receipt, record, None)?;
        j.provisional
            .insert(key.to_owned(), Running::At { seq, rank });
        if let Some(Running::At { seq: old, .. }) = before {
            j.retire(old);
        }
        Ok(())
    }

    /// `seq` is in the store.
    fn done(&self, seq: u64) {
        self.lock().retire(seq);
    }

    fn take_leftovers(&self) -> Vec<(u64, StoreRecord)> {
        std::mem::take(&mut *self.leftovers.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn take_trouble(&self) -> Option<String> {
        self.trouble
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// Empties the file once nothing is open, or rewrites it without the finished lines once
    /// they outweigh the open ones. Runs on the writer thread. The temporary file is written
    /// and fsynced outside the lock; the lock is held only to copy the lines appended since,
    /// rename and switch to the new file.
    fn tidy(&self) -> std::io::Result<()> {
        self.tidy_with(|| {})
    }

    /// [`Self::tidy`], running `meanwhile` while the new file is written (the tests journal a
    /// record there).
    fn tidy_with(&self, meanwhile: impl FnOnce()) -> std::io::Result<()> {
        let (lines, mark, path) = {
            #[cfg_attr(windows, allow(unused_mut))]
            let mut j = self.lock();
            if j.open.is_empty() {
                if j.dead == 0 {
                    return Ok(());
                }
                // Nothing open: the file is truncated in place. Windows refuses to change the
                // length through an append-only handle, so there it is rewritten empty the
                // same way it is compacted.
                #[cfg(not(windows))]
                {
                    j.file.set_len(0)?;
                    j.dead = 0;
                    return Ok(());
                }
            } else if j.dead < COMPACT_AT || j.dead <= j.live {
                return Ok(());
            }
            let lines: Vec<Vec<u8>> = j.open.values().cloned().collect();
            (lines, j.file.metadata()?.len(), j.path.clone())
        };
        let (temp, mut file) = write_temp(&path, lines.iter())?;
        let mut written: usize = lines.iter().map(Vec::len).sum();
        meanwhile();
        let mut j = self.lock();
        let now = j.file.metadata()?.len();
        if now > mark {
            use std::io::{Read as _, Seek as _};
            let mut since = vec![b'\n'];
            let mut old = File::open(&j.path)?;
            old.seek(std::io::SeekFrom::Start(mark))?;
            old.take(now - mark).read_to_end(&mut since)?;
            file.write_all(&since)?;
            written += since.len();
        }
        std::fs::rename(&temp, &j.path)?;
        j.file = file;
        // The new file holds the open lines and whatever was finished since the snapshot.
        j.dead = written.saturating_sub(j.live);
        Ok(())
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
                finished: VecDeque::new(),
            }),
            leftovers: Mutex::default(),
            trouble: Mutex::default(),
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

    fn add(
        &mut self,
        receipt: CommandId,
        record: &StoreRecord,
        replaces: Option<u64>,
    ) -> Result<u64, String> {
        let seq = self.next;
        self.next += 1;
        let line = entry_line(seq, receipt, record, replaces);
        self.write(&line).map_err(|e| e.to_string())?;
        self.live += line.len();
        self.open.insert(seq, line);
        Ok(seq)
    }

    /// `seq` is no longer open; nothing is written (a line already says so).
    fn forget(&mut self, seq: u64) {
        if let Some(line) = self.open.remove(&seq) {
            self.live -= line.len();
            self.dead += line.len();
        }
    }

    /// `seq` is no longer needed: a plain line says so. The writer thread tidies the file.
    fn retire(&mut self, seq: u64) {
        if !self.open.contains_key(&seq) {
            return;
        }
        self.forget(seq);
        let done = done_line(seq);
        match self.write(&done) {
            Ok(()) => self.dead += done.len() + 1,
            // The record is stored; its line is replayed once more, and the store keeps it once.
            Err(e) => {
                tracing::warn!(error = %e, path = %self.path.display(), "could not mark a record done in the approval journal")
            }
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

/// A record on its way to the store, and its journal line.
struct Entry {
    seq: Option<u64>,
    record: StoreRecord,
}

enum Write {
    Record(Entry),
    /// The journal could not be written: told to the failure hook.
    JournalFailed(String),
    /// Answered once every record sent before it has been tried (the caller stops waiting at
    /// its deadline).
    Flush(mpsc::Sender<()>),
    /// A flush after which the writer thread ends (the daemon closes the store).
    Close(mpsc::Sender<()>),
}

/// Writes records to the store on a thread of its own, after their answers.
pub struct StoreWriter {
    tx: Mutex<mpsc::Sender<Write>>,
    journal: Option<Arc<Journal>>,
    pending: Arc<Mutex<usize>>,
    /// Records sent (or left by a previous run) and not yet in the store.
    unstored: Arc<AtomicUsize>,
    /// Set once [`Self::close`] stops waiting: the writer makes no attempt after it.
    stopped: Arc<AtomicBool>,
    journal_trouble: Mutex<Option<String>>,
}

impl std::fmt::Debug for StoreWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreWriter")
            .field("pending", &self.pending())
            .finish_non_exhaustive()
    }
}

/// How much longer than [`FLUSH_DEADLINE`] a flush waits for the writer to answer: the attempt
/// it is in when the deadline passes may end within it; one that does not is not waited for.
const FLUSH_MARGIN: Duration = Duration::from_millis(500);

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
        let unstored = Arc::new(AtomicUsize::new(0));
        for (seq, record) in journal.iter().flat_map(|j| j.take_leftovers()) {
            unstored.fetch_add(1, Ordering::SeqCst);
            let _ = tx.send(Write::Record(Entry {
                seq: Some(seq),
                record,
            }));
        }
        let pending = Arc::new(Mutex::new(0usize));
        let stopped = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            rx,
            inbox: VecDeque::new(),
            failed: VecDeque::new(),
            append,
            journal: journal.clone(),
            retry,
            on_failure,
            pending: pending.clone(),
            unstored: unstored.clone(),
            stopped: stopped.clone(),
            flushing: false,
            retry_at: None,
        };
        std::thread::spawn(move || worker.run());
        let writer = Self {
            tx: Mutex::new(tx),
            journal,
            pending,
            unstored,
            stopped,
            journal_trouble: Mutex::default(),
        };
        if let Some(error) = writer.journal.as_ref().and_then(|j| j.take_trouble()) {
            writer.trouble(error);
        }
        writer
    }

    fn post(&self, write: Write) {
        let _ = self
            .tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .send(write);
    }

    /// The journal could not be written (or tidied when opened): kept for the health check
    /// until the daemon restarts, and told to the failure hook.
    fn trouble(&self, error: String) {
        tracing::error!(%error, "the approval journal is in trouble; a process kill could lose a record");
        *self
            .journal_trouble
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(error.clone());
        self.post(Write::JournalFailed(error));
    }

    /// Journals `record`, replacing the running record under `replacing` in the same line,
    /// and queues it.
    fn journal_and_post(&self, mut record: StoreRecord, replacing: Option<&str>) {
        let receipt = *record.receipt.get_or_insert_with(CommandId::generate);
        let seq = match &self.journal {
            Some(journal) => {
                let added = match replacing {
                    Some(key) => journal.add_replacing(key, receipt, &record),
                    None => journal.add(receipt, &record),
                };
                match added {
                    Ok(seq) => Some(seq),
                    Err(error) => {
                        self.trouble(error);
                        None
                    }
                }
            }
            None => None,
        };
        self.unstored.fetch_add(1, Ordering::SeqCst);
        self.post(Write::Record(Entry { seq, record }));
    }

    /// Journals `event` and queues it; it does not wait for the store.
    pub fn send(&self, event: ProviderEvent) {
        self.send_record(StoreRecord::from(event));
    }

    /// [`Self::send`] for a record already in the journal's form.
    pub fn send_record(&self, record: StoreRecord) {
        self.journal_and_post(record, None);
    }

    /// Journals `event` as the running record under `key`, replacing the one before unless
    /// that one's `rank` is higher (it was journaled late): it is stored only if the process
    /// ends before [`Self::send_final`] (a turn's read-only summary, which is stored when the
    /// turn finishes). Without a journal it does nothing.
    pub fn provisional(&self, key: &str, rank: u64, event: ProviderEvent) {
        if let Some(journal) = &self.journal {
            let record = StoreRecord::from(event);
            if let Err(error) = journal.provisional(key, rank, CommandId::generate(), &record) {
                self.trouble(error);
            }
        }
    }

    /// [`Self::send`] for the final record of the running record under `key`: one journal
    /// line holds it and retires the running one, and a running record journaled after it is
    /// not kept.
    pub fn send_final(&self, key: &str, event: ProviderEvent) {
        self.journal_and_post(StoreRecord::from(event), Some(key));
    }

    /// Waits until every record sent before has been tried, for at most about
    /// [`FLUSH_DEADLINE`] (an attempt that hangs is not waited for); how many are not yet in
    /// the store (they stay in the journal, and the writer keeps trying them).
    pub fn flush(&self) -> usize {
        let (done, tried) = mpsc::channel();
        self.post(Write::Flush(done));
        // Answered, past the deadline, or the writer has ended: either way, count what is left.
        let _ = tried.recv_timeout(FLUSH_DEADLINE + FLUSH_MARGIN);
        self.unstored.load(Ordering::SeqCst)
    }

    /// The last flush, before the store closes: every record sent before is tried once more
    /// (each record that failed gets one more attempt), for at most about [`FLUSH_DEADLINE`],
    /// and then the writer thread ends. Once it returns no attempt is started, so the store
    /// can be closed under it. How many records are not in the store: they stay in the
    /// journal for the next start.
    pub fn close(&self) -> usize {
        let (done, tried) = mpsc::channel();
        self.post(Write::Close(done));
        let _ = tried.recv_timeout(FLUSH_DEADLINE + FLUSH_MARGIN);
        self.stopped.store(true, Ordering::SeqCst);
        self.unstored.load(Ordering::SeqCst)
    }

    /// How many records failed and wait to be tried again.
    pub fn pending(&self) -> usize {
        *self.pending.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Why the journal was in trouble, once it has been (until the daemon restarts).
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
    unstored: Arc<AtomicUsize>,
    stopped: Arc<AtomicBool>,
    /// A flush waits: until it is answered each record is tried once, with no backoff. The
    /// caller stops waiting at its deadline (and a little after), whatever the writer is doing.
    flushing: bool,
    /// When the records that failed are tried again (every [`Retry::later`], even while new
    /// records keep coming); a flush tries them too. Never before each new record.
    retry_at: Option<Instant>,
}

impl Worker {
    fn run(mut self) {
        loop {
            if self.stopped.load(Ordering::SeqCst) {
                break;
            }
            while let Ok(write) = self.rx.try_recv() {
                self.take(write);
            }
            if self.retry_at.is_some_and(|at| Instant::now() >= at) {
                self.retry_failed();
                continue;
            }
            let Some(write) = self.inbox.pop_front() else {
                let next = match self.retry_at {
                    None => self
                        .rx
                        .recv()
                        .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                    Some(at) => self
                        .rx
                        .recv_timeout(at.saturating_duration_since(Instant::now())),
                };
                match next {
                    Ok(write) => self.take(write),
                    // The retry is due: tried at the top of the loop.
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                continue;
            };
            match write {
                Write::Record(entry) => self.store(entry),
                Write::JournalFailed(error) => self.report(&error),
                Write::Flush(done) => self.answer(&done),
                Write::Close(done) => {
                    self.answer(&done);
                    break;
                }
            }
        }
    }

    /// Answers a flush: each record that failed is tried once more first.
    fn answer(&mut self, done: &mpsc::Sender<()>) {
        self.retry_failed();
        let waiting = self.unstored.load(Ordering::SeqCst);
        if waiting > 0 {
            tracing::warn!(
                waiting,
                "records not yet in the store are left in the approval journal"
            );
        }
        let _ = done.send(());
        self.flushing = self
            .inbox
            .iter()
            .any(|w| matches!(w, Write::Flush(_) | Write::Close(_)));
    }

    /// Queues `write`; a flush makes the writer skip backoff until it is answered.
    fn take(&mut self, write: Write) {
        if matches!(write, Write::Flush(_) | Write::Close(_)) {
            self.flushing = true;
        }
        self.inbox.push_back(write);
    }

    fn attempt(&mut self, record: &StoreRecord) -> Result<(), String> {
        match catch_unwind(AssertUnwindSafe(|| (self.append)(record))) {
            Ok(result) => result,
            Err(panic) => Err(panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "the store panicked".to_owned())),
        }
    }

    /// The record is in the store: marked done in the journal, which is tidied if it needs it.
    fn stored(&self, seq: Option<u64>) {
        self.unstored.fetch_sub(1, Ordering::SeqCst);
        if let Some(journal) = self.journal.as_ref() {
            if let Some(seq) = seq {
                journal.done(seq);
            }
            if let Err(error) = journal.tidy() {
                tracing::warn!(%error, "could not tidy the approval journal; it is tidied when it is next opened");
            }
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
                    if self.flushing {
                        return true;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => return false,
                Err(mpsc::RecvTimeoutError::Disconnected) => return true,
            }
        }
    }

    fn store(&mut self, entry: Entry) {
        let mut result = self.attempt(&entry.record);
        for wait in self.retry.backoff.clone() {
            if result.is_ok() || self.flushing || self.pause(wait) {
                break;
            }
            result = self.attempt(&entry.record);
        }
        match result {
            Ok(()) => self.stored(entry.seq),
            Err(error) => {
                self.failed.push_back(entry);
                self.retry_at
                    .get_or_insert_with(|| Instant::now() + self.retry.later);
                self.set_pending();
                tracing::error!(%error, waiting = self.failed.len(), "a record could not be written to the store; it is kept and tried again");
                self.report(&error);
            }
        }
    }

    /// One more try at each record that failed, in order, until the writer is stopped.
    fn retry_failed(&mut self) {
        let mut left = VecDeque::new();
        while let Some(entry) = self.failed.pop_front() {
            if self.stopped.load(Ordering::SeqCst) {
                left.push_back(entry);
                continue;
            }
            match self.attempt(&entry.record) {
                Ok(()) => self.stored(entry.seq),
                Err(_) => left.push_back(entry),
            }
        }
        self.failed = left;
        self.retry_at = (!self.failed.is_empty()).then(|| Instant::now() + self.retry.later);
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

    /// A store that fails slowly: the flush returns near its deadline with every record left
    /// (in the journal), and no record waits out a backoff while it waits.
    #[test]
    fn a_flush_returns_at_its_deadline_while_the_store_fails_slowly() {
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
        let started = Instant::now();
        assert_eq!(writer.flush(), 4);
        assert!(started.elapsed() < FLUSH_DEADLINE + FLUSH_MARGIN + Duration::from_millis(200));
        // Two attempts fit in the wait (three when the first starts before the flush is
        // sent); the caller does not wait for the rest.
        let tries = tries.load(Ordering::SeqCst);
        assert!((2..=3).contains(&tries), "{tries} attempts");
    }

    /// A store that keeps taking records, but more slowly than the deadline allows for the
    /// queue in front of the flush: the flush ends near its deadline, every record is then in
    /// the store or still open in the journal, and the next start stores the rest, each once.
    #[test]
    fn a_flush_that_cuts_off_a_slow_store_leaves_the_rest_for_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let stored = Arc::new(Mutex::new(Vec::<u64>::new()));
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let alive = Arc::new(());
        let (journal, _) = Journal::open(&path).unwrap();
        let (sink, shut, held) = (stored.clone(), closed.clone(), alive.clone());
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                let _ = &held;
                // The daemon closes the store once its flush is over.
                if shut.load(Ordering::SeqCst) {
                    return Err("the store is closed".into());
                }
                std::thread::sleep(Duration::from_millis(25));
                sink.lock().unwrap().push(n(r));
                Ok(())
            }),
            Some(journal),
            quick(),
            quiet(),
        );
        let records = (FLUSH_DEADLINE.as_millis() / 25 + 40) as u64;
        for i in 0..records {
            writer.send(event(i));
        }
        let started = Instant::now();
        let left = writer.flush();
        let took = started.elapsed();
        closed.store(true, Ordering::SeqCst);
        assert!(
            left > 0,
            "{records} records at 25 ms each all fit in the deadline"
        );
        assert!(
            took < FLUSH_DEADLINE + FLUSH_MARGIN + Duration::from_millis(200),
            "{took:?}"
        );
        // The writer ends once it has tried what it holds; then the journal is read.
        drop(writer);
        let until = Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(&alive) > 1 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(Arc::strong_count(&alive), 1, "the writer thread still runs");
        let first = stored.lock().unwrap().clone();
        let (journal, open) = Journal::open(&path).unwrap();
        assert_eq!(
            first.len() + open.len(),
            records as usize,
            "{} stored, {} open",
            first.len(),
            open.len()
        );
        // The next start.
        closed.store(false, Ordering::SeqCst);
        let sink = stored.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                sink.lock().unwrap().push(n(r));
                Ok(())
            }),
            Some(journal),
            quick(),
            quiet(),
        );
        assert_eq!(writer.flush(), 0);
        let mut all = stored.lock().unwrap().clone();
        all.sort_unstable();
        assert_eq!(
            all,
            (0..records).collect::<Vec<_>>(),
            "every record stored once"
        );
    }

    /// Waits up to 10 s for the writer thread holding `alive`'s clone to end.
    fn ended(alive: &Arc<()>) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(alive) > 1 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        Arc::strong_count(alive) == 1
    }

    /// Closing with the store down: each record is tried once when it comes and once by the
    /// close (its backoff cut short), and then the writer thread ends.
    #[test]
    fn closing_tries_each_failed_record_once_more_and_ends_the_writer() {
        let alive = Arc::new(());
        let held = alive.clone();
        let attempts = Arc::new(Mutex::new(HashMap::<u64, usize>::new()));
        let seen = attempts.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                let _ = &held;
                *seen.lock().unwrap().entry(n(r)).or_default() += 1;
                Err("down".into())
            }),
            None,
            Retry {
                backoff: Vec::new(),
                later: Duration::from_secs(3600),
            },
            quiet(),
        );
        for i in 0..40 {
            writer.send(event(i));
        }
        assert_eq!(writer.close(), 40);
        assert!(ended(&alive), "the writer thread still runs after close");
        let attempts = attempts.lock().unwrap();
        assert_eq!(attempts.len(), 40);
        assert!(attempts.values().all(|a| *a == 2), "{attempts:?}");
        drop(writer);
    }

    /// Once `close` returns, the writer starts no attempt at a record still queued: the store
    /// can be closed under it (an attempt already started may end).
    #[test]
    fn no_record_is_tried_after_close_returns() {
        let alive = Arc::new(());
        let held = alive.clone();
        let started = Arc::new(AtomicUsize::new(0));
        let s = started.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |_: &StoreRecord| {
                let _ = &held;
                s.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(400));
                Ok(())
            }),
            None,
            quick(),
            quiet(),
        );
        for i in 0..20 {
            writer.send(event(i));
        }
        let left = writer.close();
        // An attempt that passed the stop check as `close` returned has started by now.
        std::thread::sleep(Duration::from_millis(50));
        let at_close = started.load(Ordering::SeqCst);
        assert!(left > 0, "every record fit in the close");
        assert!(ended(&alive), "the writer thread still runs after close");
        assert_eq!(
            started.load(Ordering::SeqCst),
            at_close,
            "attempts after close"
        );
        drop(writer);
    }

    /// The same once the close is trying the records that failed: none is started after it
    /// returns.
    #[test]
    fn no_failed_record_is_tried_again_after_close_returns() {
        let alive = Arc::new(());
        let held = alive.clone();
        let tried = Arc::new(Mutex::new(HashMap::<u64, usize>::new()));
        let seen = tried.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                let _ = &held;
                let again = {
                    let mut tried = seen.lock().unwrap();
                    let count = tried.entry(n(r)).or_default();
                    *count += 1;
                    *count > 1
                };
                // The first attempt fails at once, the close's attempt slowly.
                if again {
                    std::thread::sleep(Duration::from_millis(1000));
                }
                Err("down".into())
            }),
            None,
            Retry {
                backoff: Vec::new(),
                later: Duration::from_secs(3600),
            },
            quiet(),
        );
        for i in 0..6 {
            writer.send(event(i));
        }
        assert_eq!(writer.close(), 6);
        // An attempt that passed the stop check as `close` returned has started by now.
        std::thread::sleep(Duration::from_millis(50));
        let again = |tried: &HashMap<u64, usize>| tried.values().filter(|a| **a > 1).count();
        let at_close = again(&tried.lock().unwrap());
        assert!(
            at_close < 6,
            "every failed record was tried again within the close"
        );
        assert!(ended(&alive), "the writer thread still runs after close");
        assert_eq!(
            again(&tried.lock().unwrap()),
            at_close,
            "tried again after close"
        );
        drop(writer);
    }

    /// A record that failed is tried again every `Retry::later`, even while new records keep
    /// coming, and not before each of them.
    #[test]
    fn a_failed_record_is_tried_again_on_its_tick_while_records_keep_coming() {
        let later = Duration::from_millis(100);
        // When each try of record 0 started.
        let tries = Arc::new(Mutex::new(Vec::<Instant>::new()));
        let seen = tries.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                if n(r) == 0 {
                    seen.lock().unwrap().push(Instant::now());
                    Err("invalid".into())
                } else {
                    Ok(())
                }
            }),
            None,
            Retry {
                backoff: Vec::new(),
                later,
            },
            quiet(),
        );
        writer.send(event(0));
        // A record every 10 ms (or as soon after as the machine wakes this thread): the channel
        // is never idle for 100 ms.
        for i in 1..=100 {
            writer.send(event(i));
            std::thread::sleep(Duration::from_millis(10));
        }
        let tries = tries.lock().unwrap().clone();
        drop(writer);
        // Tried again while the records kept coming.
        assert!(tries.len() >= 3, "record 0 tried {} times", tries.len());
        // Never sooner than a tick after the try before, however long the machine took over
        // the sleeps above (under coverage on a busy runner a second of them can take many):
        // a try before each new record would be about 10 ms after the last.
        for (i, pair) in tries.windows(2).enumerate() {
            let gap = pair[1].duration_since(pair[0]);
            assert!(
                gap >= later,
                "record 0 tried again {gap:?} after try {i} of {}",
                tries.len()
            );
        }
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
    /// comes back after a kill (the latest only), and is gone once its final record is sent.
    #[test]
    fn a_running_record_is_kept_only_in_the_journal_until_its_final_record() {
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
        w.provisional("turn/read", 1, event(1));
        w.provisional("turn/read", 2, event(2));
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
        // Not killed: the final record is sent in place of the running one.
        std::fs::write(&path, "").unwrap();
        let (journal, _) = Journal::open(&path).unwrap();
        let w = writer(journal);
        w.provisional("turn/read", 3, event(3));
        w.send_final("turn/read", event(4));
        assert_eq!(w.flush(), 0);
        drop(w);
        let (_, left) = Journal::open(&path).unwrap();
        assert!(left.is_empty(), "{left:?}");
    }

    /// A running record with a lower rank than the one journaled before it (it was counted
    /// first but journaled late) does not replace it.
    #[test]
    fn a_running_record_ranked_below_the_one_before_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        let w = StoreWriter::spawn(
            Arc::new(|_: &StoreRecord| Ok(())),
            Some(journal),
            quick(),
            quiet(),
        );
        w.provisional("turn/read", 2, event(2));
        w.provisional("turn/read", 1, event(1));
        // An equal rank replaces it (the same count, journaled again).
        w.provisional("other", 1, event(10));
        w.provisional("other", 1, event(11));
        drop(w);
        let (_, left) = Journal::open(&path).unwrap();
        assert_eq!(
            left,
            vec![StoreRecord::from(event(2)), StoreRecord::from(event(11))]
        );
    }

    /// The final record and the running one it replaces are one journal line: a kill right
    /// after it replays the final record only, and a running record journaled after it (late)
    /// is not kept.
    #[test]
    fn a_final_record_replaces_the_running_one_in_the_same_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        // A store that never takes anything: what a kill leaves is what the journal holds.
        let w = StoreWriter::spawn(
            Arc::new(|_: &StoreRecord| Err("down".into())),
            Some(journal),
            Retry {
                backoff: Vec::new(),
                later: Duration::from_secs(60),
            },
            quiet(),
        );
        w.provisional("turn/read", 1, event(1));
        w.send_final("turn/read", event(2));
        w.provisional("turn/read", 3, event(3));
        let lines = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            lines.lines().filter(|l| !l.is_empty()).count(),
            2,
            "{lines}"
        );
        drop(w);
        let (_, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![StoreRecord::from(event(2))]);
    }

    /// The journal remembers at most [`FINISHED_KEPT`] finished running records, the latest:
    /// past it the oldest is forgotten.
    #[test]
    fn the_finished_running_records_remembered_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        let record = StoreRecord::from(event(1));
        for turn in 0..FINISHED_KEPT + 10 {
            let key = format!("turn-{turn}");
            journal
                .provisional(&key, 1, CommandId::generate(), &record)
                .unwrap();
            journal
                .add_replacing(&key, CommandId::generate(), &record)
                .unwrap();
            // Finishing it twice does not count it twice.
            journal
                .add_replacing(&key, CommandId::generate(), &record)
                .unwrap();
        }
        let j = journal.lock();
        assert_eq!(j.finished.len(), FINISHED_KEPT);
        assert_eq!(j.provisional.len(), FINISHED_KEPT);
        let latest = format!("turn-{}", FINISHED_KEPT + 9);
        assert_eq!(j.provisional.get(&latest), Some(&Running::Finished));
        assert!(!j.provisional.contains_key("turn-0"));
    }

    /// The writer thread rewrites the journal once its finished lines outweigh the open ones,
    /// and keeps the lines journaled while it wrote the new file.
    #[test]
    fn the_writer_tidies_the_journal_and_keeps_what_was_journaled_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        let journal = Arc::new(journal);
        let stuck = StoreRecord::from(event(0));
        journal.append(&stuck).unwrap();
        for i in 1..200 {
            let seq = journal.append(&StoreRecord::from(event(i))).unwrap();
            journal.done(seq);
        }
        let before = std::fs::metadata(&path).unwrap().len();
        // One record journaled while the new file is written, one after the switch.
        let meanwhile = StoreRecord::from(event(500));
        journal
            .tidy_with(|| {
                journal.append(&meanwhile).unwrap();
            })
            .unwrap();
        let after = StoreRecord::from(event(501));
        journal.append(&after).unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        assert!(size < before / 4, "{before} bytes before, {size} after");
        drop(journal);
        let (_, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![stuck, meanwhile, after]);
    }

    /// A journal that could not be tidied when it was opened is reported, and still used.
    #[test]
    fn a_journal_whose_rewrite_failed_at_open_is_reported_and_still_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        std::fs::create_dir(dir.path().join("j.jsonl.tmp")).unwrap();
        let (journal, _) = Journal::open(&path).unwrap();
        let reported = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = reported.clone();
        let w = StoreWriter::spawn(
            Arc::new(|_: &StoreRecord| Err("down".into())),
            Some(journal),
            Retry {
                backoff: Vec::new(),
                later: Duration::from_secs(60),
            },
            Arc::new(move |error: &str, _| sink.lock().unwrap().push(error.to_owned())),
        );
        w.send(event(7));
        assert!(
            w.journal_trouble().is_some_and(|t| t.contains("rewrite")),
            "{:?}",
            w.journal_trouble()
        );
        w.flush();
        assert!(
            reported
                .lock()
                .unwrap()
                .iter()
                .any(|e| e.contains("rewrite")),
            "{:?}",
            reported.lock().unwrap()
        );
        drop(w);
        std::fs::remove_dir(dir.path().join("j.jsonl.tmp")).unwrap();
        let (_, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![StoreRecord::from(event(7))]);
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

/// Review round 5 of #578: probes that pass (compaction, a kill mid-rename, a torn final line,
/// the finished-key cap, a failed rewrite at open, a replay's receipt).
#[cfg(test)]
mod review_r5_probes {
    use super::*;
    use serde_json::json;
    use std::collections::HashSet;

    fn quiet() -> StoreFailure {
        Arc::new(|_, _| {})
    }

    fn event(n: u64) -> ProviderEvent {
        ProviderEvent::new("T", json!({ "n": n }))
    }

    fn rec(n: u64) -> StoreRecord {
        StoreRecord::from(event(n))
    }

    fn n(r: &StoreRecord) -> u64 {
        r.payload["n"].as_u64().unwrap()
    }

    /// A journal holding one stuck record (`rec(0)`) and enough finished lines that the next
    /// `tidy` rewrites it.
    fn journal_due_for_a_rewrite(path: &Path) -> Journal {
        let (journal, _) = Journal::open(path).unwrap();
        journal.append(&rec(0)).unwrap();
        for i in 1..200 {
            let seq = journal.append(&rec(i)).unwrap();
            journal.done(seq);
        }
        journal
    }

    /// R5-2. Lines journaled while the new file is written survive the rename, whatever they
    /// are: a final record that replaces a running one the snapshot holds, a record stored
    /// (its done line), a running record under another key.
    #[test]
    fn r5_2_a_tidy_keeps_a_final_a_done_and_a_running_record_written_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let journal = Arc::new(journal_due_for_a_rewrite(&path));
        journal
            .provisional("k", 1, CommandId::generate(), &rec(900))
            .unwrap();
        let in_the_snapshot = journal.append(&rec(901)).unwrap();
        let before = std::fs::metadata(&path).unwrap().len();
        journal
            .tidy_with(|| {
                journal
                    .add_replacing("k", CommandId::generate(), &rec(902))
                    .unwrap();
                journal.done(in_the_snapshot);
                journal
                    .provisional("k2", 3, CommandId::generate(), &rec(903))
                    .unwrap();
            })
            .unwrap();
        let size = std::fs::metadata(&path).unwrap().len();
        assert!(size < before / 4, "{before} bytes before, {size} after");
        drop(journal);
        let (_, left) = Journal::open(&path).unwrap();
        assert_eq!(
            left.iter().map(n).collect::<Vec<_>>(),
            vec![0, 902, 903],
            "{left:?}"
        );
    }

    /// R5-3. A kill between the temporary file's fsync and the rename leaves the journal as it
    /// was and a temporary file beside it; the next open replays the journal, not the
    /// temporary file, and tidies without trouble.
    #[test]
    fn r5_3_a_kill_before_the_rename_leaves_the_journal_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let temp = dir.path().join("j.jsonl.tmp");
        let journal = journal_due_for_a_rewrite(&path);
        let before = std::fs::read(&path).unwrap();
        let killed = std::panic::catch_unwind(AssertUnwindSafe(|| {
            journal.tidy_with(|| panic!("killed before the rename"))
        }));
        assert!(killed.is_err());
        assert!(temp.exists(), "no temporary file was left");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        drop(journal);
        let (reopened, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![rec(0)]);
        assert_eq!(reopened.take_trouble(), None);
        assert!(!temp.exists(), "the stale temporary file is still there");
    }

    /// R5-4. A stale temporary file, whatever it holds, is neither replayed nor an obstacle.
    #[test]
    fn r5_4_a_stale_temporary_file_at_open_is_neither_replayed_nor_an_obstacle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        journal.append(&rec(1)).unwrap();
        drop(journal);
        let stale = r#"{"s":0,"r":{"event_type":"T","payload":{"n":999},"tags":[]}}"#;
        std::fs::write(dir.path().join("j.jsonl.tmp"), format!("{stale}\n")).unwrap();
        let (journal, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![rec(1)]);
        assert_eq!(journal.take_trouble(), None, "the rewrite failed");
    }

    /// R5-5. A kill in the middle of the one line that holds a final record and retires the
    /// running one: wherever it is cut, the next start replays one record. The running one
    /// when the line is torn, the final one once it is whole.
    #[test]
    fn r5_5_a_final_line_cut_anywhere_replays_exactly_one_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        journal
            .provisional("k", 1, CommandId::generate(), &rec(1))
            .unwrap();
        journal
            .add_replacing("k", CommandId::generate(), &rec(2))
            .unwrap();
        drop(journal);
        let bytes = std::fs::read(&path).unwrap();
        let end = bytes.len() - 1;
        let start = bytes[..end].iter().rposition(|b| *b == b'\n').unwrap() + 1;
        let whole = end - start;
        for cut in [0, 1, whole / 4, whole / 2, whole - 2, whole - 1, whole] {
            let case = dir.path().join(format!("cut-{cut}.jsonl"));
            std::fs::write(&case, &bytes[..start + cut]).unwrap();
            let (_, left) = Journal::open(&case).unwrap();
            let want = if cut == whole { rec(2) } else { rec(1) };
            assert_eq!(left, vec![want], "cut {cut} of {whole} bytes");
        }
    }

    /// R5-6. A key finished again after its marker was evicted is remembered once, and a
    /// running record journaled late under it is dropped.
    #[test]
    fn r5_6_a_key_finished_again_after_its_marker_was_evicted_is_remembered_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        journal
            .add_replacing("first", CommandId::generate(), &rec(1))
            .unwrap();
        for turn in 0..FINISHED_KEPT {
            journal
                .add_replacing(&format!("turn-{turn}"), CommandId::generate(), &rec(1))
                .unwrap();
        }
        assert!(!journal.lock().provisional.contains_key("first"));
        journal
            .add_replacing("first", CommandId::generate(), &rec(2))
            .unwrap();
        {
            let j = journal.lock();
            assert_eq!(j.finished.len(), FINISHED_KEPT);
            assert_eq!(j.finished.iter().filter(|k| *k == "first").count(), 1);
            assert_eq!(j.provisional.len(), FINISHED_KEPT);
            assert_eq!(j.provisional.get("first"), Some(&Running::Finished));
        }
        journal
            .provisional("first", 9, CommandId::generate(), &rec(3))
            .unwrap();
        let j = journal.lock();
        assert_eq!(j.provisional.get("first"), Some(&Running::Finished));
        assert!(
            !j.open
                .values()
                .any(|l| l.windows(5).any(|w| w == b"\"n\":3")),
            "a late running record was journaled"
        );
    }

    /// R5-7. A journal whose rewrite failed at open takes what is appended to the old file,
    /// marks the replayed records done in it, and is reported; the next start finds nothing
    /// open.
    #[test]
    fn r5_7_a_journal_whose_rewrite_failed_marks_replayed_records_done_in_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let (journal, _) = Journal::open(&path).unwrap();
        journal.append(&rec(1)).unwrap();
        drop(journal);
        std::fs::create_dir(dir.path().join("j.jsonl.tmp")).unwrap();
        let (journal, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![rec(1)]);
        let stored = Arc::new(Mutex::new(Vec::<u64>::new()));
        let sink = stored.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                sink.lock().unwrap().push(n(r));
                Ok(())
            }),
            Some(journal),
            Retry::default(),
            quiet(),
        );
        writer.send(event(2));
        assert_eq!(writer.flush(), 0);
        assert!(
            writer
                .journal_trouble()
                .is_some_and(|t| t.contains("rewrite")),
            "{:?}",
            writer.journal_trouble()
        );
        drop(writer);
        assert_eq!(*stored.lock().unwrap(), vec![1, 2]);
        std::fs::remove_dir(dir.path().join("j.jsonl.tmp")).unwrap();
        let (_, left) = Journal::open(&path).unwrap();
        assert!(left.is_empty(), "records still open: {left:?}");
    }

    /// R5-8. The same entry replayed is the same command: a record whose acknowledgement was
    /// lost (the store took it, the writer was told it failed) comes back from the journal at
    /// the next start under the receipt it had, so a store that keeps commands once stores it
    /// once.
    #[test]
    fn r5_8_a_replayed_record_is_stored_once_under_its_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.jsonl");
        let store = Arc::new(Mutex::new(HashSet::<String>::new()));
        let appends = Arc::new(AtomicUsize::new(0));
        let first = |ack_lost: bool| {
            let (store, appends) = (store.clone(), appends.clone());
            Arc::new(move |r: &StoreRecord| -> Result<(), String> {
                appends.fetch_add(1, Ordering::SeqCst);
                let receipt = r.receipt.expect("a record carries its receipt").to_string();
                store.lock().unwrap().insert(receipt);
                if ack_lost {
                    Err("the acknowledgement was lost".into())
                } else {
                    Ok(())
                }
            })
        };
        let (journal, _) = Journal::open(&path).unwrap();
        let retry = Retry {
            backoff: Vec::new(),
            later: Duration::from_secs(3600),
        };
        let writer = StoreWriter::spawn(first(true), Some(journal), retry.clone(), quiet());
        writer.send(event(1));
        assert_eq!(writer.flush(), 1);
        drop(writer);
        let (journal, left) = Journal::open(&path).unwrap();
        assert_eq!(left, vec![rec(1)]);
        let writer = StoreWriter::spawn(first(false), Some(journal), retry, quiet());
        assert_eq!(writer.flush(), 0);
        drop(writer);
        assert!(appends.load(Ordering::SeqCst) >= 3, "{appends:?}");
        assert_eq!(
            store.lock().unwrap().len(),
            1,
            "stored under several receipts"
        );
        let (_, left) = Journal::open(&path).unwrap();
        assert!(left.is_empty(), "{left:?}");
    }
}

/// Review round 5 of #578: failing before the fix.
#[cfg(test)]
mod review_r5 {
    use super::*;
    use serde_json::json;

    fn quiet() -> StoreFailure {
        Arc::new(|_, _| {})
    }

    fn event(n: u64) -> ProviderEvent {
        ProviderEvent::new("T", json!({ "n": n }))
    }

    fn n(r: &StoreRecord) -> u64 {
        r.payload["n"].as_u64().unwrap()
    }

    /// R5-1. The writer's contract (module doc, PR body): a record that fails is "retried
    /// later, after the records behind it", "at every flush" and every `Retry::later`, and a
    /// flush gives each record one attempt. `store` instead retries every record that has
    /// failed before it tries each new one, so with the store down the attempts grow with the
    /// square of the queue: the first record is tried once for every record behind it. With
    /// `giving_up` deleted nothing else ends it, in a flush or out of one (a flush's caller
    /// stops waiting at 2.5 s, the writer does not). F13's backlog is 3000 records: about
    /// 4.5 million attempts at a store that refuses. Counted, not timed.
    #[test]
    fn r5_1_a_store_that_is_down_is_not_retried_for_every_record_queued_behind_it() {
        let attempts = Arc::new(Mutex::new(HashMap::<u64, usize>::new()));
        let seen = attempts.clone();
        let writer = StoreWriter::spawn(
            Arc::new(move |r: &StoreRecord| {
                *seen.lock().unwrap().entry(n(r)).or_default() += 1;
                Err("down".into())
            }),
            None,
            Retry {
                backoff: Vec::new(),
                // Never, in this test: only the first try and the flush's retry remain.
                later: Duration::from_secs(3600),
            },
            quiet(),
        );
        for i in 0..40 {
            writer.send(event(i));
        }
        assert_eq!(writer.flush(), 40);
        let attempts = attempts.lock().unwrap();
        let (most, record) = attempts.iter().map(|(r, a)| (*a, *r)).max().unwrap();
        let total: usize = attempts.values().sum();
        assert!(
            most <= 2,
            "record {record} was tried {most} times by one flush ({total} attempts for 40 records)"
        );
    }
}
