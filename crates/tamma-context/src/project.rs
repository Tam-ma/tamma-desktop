//! One project's folder: its index, live and sealed segments, blobs and `tmp/`.
//!
//! Only the writer thread holds a [`Project`]. A batch appends its frames, syncs the segments,
//! and only then commits the index, so the index never points at bytes that are not on disk.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::{ContextError, Result};
use crate::frame::{self, FRAME_HEAD, HEADER_LEN, MAX_BODY};
use crate::names::{pad, thread_dir_name, ThreadKey};
use crate::perms::{self, Owner};
use crate::projections::{
    self, ContextSnapshot, DecisionsProjection, ProjectionKind, RecallChainEntry, RecallResult,
    SummaryProjection, MAX_CHAIN_DEPTH,
};
use crate::record::{redact_record, Receipt, Record};
use crate::search::{self, SearchHit, ThreadSummary};

pub(crate) const INDEX: &str = "index.sqlite";
const ZSTD_LEVEL: i32 = 3;

/// The `data` fields that move to a blob once they reach [`BLOB_MIN`] bytes after redaction.
pub(crate) const BLOB_FIELDS: [&str; 7] = [
    "text",
    "input",
    "result",
    "error",
    "prompt",
    "output",
    "tool_calls",
];
pub(crate) const BLOB_MIN: usize = 4096;
/// A value above this is cut to it before hashing.
pub(crate) const BLOB_CAP: usize = 32 << 20;
const HEAD_CHARS: usize = 512;
/// Copies kept in `quarantine/<thread_dir>/`; older ones are deleted.
const QUARANTINE_KEEP: usize = 4;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS threads (thread_key TEXT PRIMARY KEY, dir TEXT NOT NULL UNIQUE,
    workflow_id TEXT, thread_id TEXT, stage_id TEXT,
    next_seq INTEGER NOT NULL, created_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS segments (thread_key TEXT NOT NULL, first_seq INTEGER NOT NULL, last_seq INTEGER,
    state TEXT NOT NULL CHECK (state IN ('live','sealed')),
    bytes_raw INTEGER NOT NULL, bytes_stored INTEGER NOT NULL,
    PRIMARY KEY (thread_key, first_seq));
CREATE TABLE IF NOT EXISTS records (thread_key TEXT NOT NULL, seq INTEGER NOT NULL, kind TEXT NOT NULL,
    at_ms INTEGER NOT NULL, turn_id TEXT, attempt_id TEXT, call_id TEXT,
    segment_first_seq INTEGER NOT NULL, offset INTEGER NOT NULL, len INTEGER NOT NULL,
    PRIMARY KEY (thread_key, seq));
CREATE INDEX IF NOT EXISTS records_turn ON records (turn_id);
CREATE INDEX IF NOT EXISTS records_call ON records (call_id);
CREATE TABLE IF NOT EXISTS blobs (hash TEXT PRIMARY KEY, bytes INTEGER NOT NULL, stored_bytes INTEGER NOT NULL,
    refs INTEGER NOT NULL, created_ms INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS record_blobs (thread_key TEXT NOT NULL, seq INTEGER NOT NULL, hash TEXT NOT NULL,
    PRIMARY KEY (thread_key, seq, hash));
INSERT OR IGNORE INTO meta (key, value) VALUES ('schema_version', '1');
";

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub(crate) fn compress(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut enc = zstd::stream::Encoder::new(Vec::new(), ZSTD_LEVEL)?;
    enc.include_checksum(true)?;
    enc.write_all(bytes)?;
    Ok(enc.finish()?)
}

fn decompress(stored: &[u8], what: &Path) -> Result<Vec<u8>> {
    zstd::stream::decode_all(stored)
        .map_err(|e| ContextError::Corrupt(format!("{}: {e}", what.display())))
}

/// Cuts `text` to at most `cap` bytes on a char boundary.
fn cut(text: &str, cap: usize) -> &str {
    let mut end = cap.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// `<hex>` of a `sha256:<hex>` reference, when it is exactly 64 hex characters: the only
/// shape that is ever used as a path.
fn blob_hash(hash_ref: &str) -> Option<&str> {
    hash_ref
        .strip_prefix("sha256:")
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Whether a value has the shape of a blob stub. One the writer did not make is forged.
fn is_stub(value: &Value) -> bool {
    value.get("$blob").is_some()
}

/// The blobs a record's `data` references: hash to original length.
fn blob_refs(data: &Value) -> BTreeMap<String, u64> {
    BLOB_FIELDS
        .iter()
        .filter_map(|k| {
            let stub = data.get(*k)?;
            let hash = blob_hash(stub.get("$blob")?.as_str()?)?;
            // The blob holds the kept bytes: the original length less what the cap cut.
            let bytes = stub["bytes"].as_u64().unwrap_or(0);
            let cut = stub["truncated_bytes"].as_u64().unwrap_or(0);
            Some((hash.to_owned(), bytes.saturating_sub(cut)))
        })
        .collect()
}

/// Opens (creating owner-only first, so `-wal` and `-shm` inherit `0600`) a project index.
fn open_index(dir: &Path) -> Result<Connection> {
    let path = dir.join(INDEX);
    perms::private_options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    let conn = Connection::open(&path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    // FULL: a commit is on disk before it returns, so a seal's index update is durable before
    // its `.seg` is unlinked, and a receipt never outlives its index row.
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch(search::SEARCH_SCHEMA)?;
    Ok(conn)
}

/// Re-counts each blob's references from `record_blobs`.
fn recount(tx: &Transaction<'_>, hashes: &BTreeSet<String>) -> Result<()> {
    for hash in hashes {
        tx.execute(
            "UPDATE blobs SET refs = (SELECT COUNT(*) FROM record_blobs rb WHERE rb.hash = blobs.hash)
             WHERE hash = ?1",
            [hash],
        )?;
    }
    Ok(())
}

/// Drops the index rows of the segment `first` of the thread in folder `dir` from `offset` on.
fn delete_from(tx: &Transaction<'_>, dir: &str, first: u64, offset: u64) -> Result<()> {
    const PICK: &str = "thread_key = (SELECT thread_key FROM threads WHERE dir = ?1)
        AND segment_first_seq = ?2 AND offset >= ?3";
    let hashes = {
        let mut stmt = tx.prepare(&format!(
            "SELECT DISTINCT hash FROM record_blobs WHERE (thread_key, seq) IN
             (SELECT thread_key, seq FROM records WHERE {PICK})"
        ))?;
        let rows = stmt.query_map(params![dir, first, offset], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<BTreeSet<_>>>()?
    };
    search::delete_search_for_segment(tx, dir, first, offset)?;
    tx.execute(
        &format!(
            "DELETE FROM record_blobs WHERE (thread_key, seq) IN
             (SELECT thread_key, seq FROM records WHERE {PICK})"
        ),
        params![dir, first, offset],
    )?;
    tx.execute(
        &format!("DELETE FROM records WHERE {PICK}"),
        params![dir, first, offset],
    )?;
    recount(tx, &hashes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveSeg {
    first_seq: u64,
    len: u64,
}

#[derive(Debug)]
struct ThreadState {
    dir: String,
    workflow_id: Option<String>,
    thread_id: Option<String>,
    stage_id: Option<String>,
    next_seq: u64,
    created_ms: i64,
    last_ms: i64,
    live: Option<LiveSeg>,
}

/// One segment's bytes for this batch.
#[derive(Debug)]
struct Append {
    dir: String,
    first_seq: u64,
    new: bool,
    len_after: u64,
    buf: Vec<u8>,
}

/// One record's index row for this batch.
#[derive(Debug)]
struct Row {
    key: ThreadKey,
    seq: u64,
    kind: String,
    at_ms: i64,
    turn_id: Option<String>,
    attempt_id: Option<String>,
    call_id: Option<String>,
    first_seq: u64,
    offset: u64,
    len: u32,
    hashes: BTreeSet<String>,
    record: Record,
}

#[derive(Debug, Default)]
struct Batch {
    appends: BTreeMap<ThreadKey, Append>,
    new_blobs: BTreeMap<String, (usize, usize)>,
    rows: Vec<Row>,
}

/// A segment to seal: its thread, folder, last seq and live state.
type Sealable = (ThreadKey, String, u64, LiveSeg);

/// The last decompressed sealed segment, kept for the next read.
pub(crate) type SegCache = Option<(PathBuf, Arc<Vec<u8>>)>;

#[derive(Debug)]
pub(crate) struct Project {
    pub(crate) id: String,
    dir: PathBuf,
    conn: Connection,
    owner: Owner,
    threads: HashMap<ThreadKey, ThreadState>,
    tmp_seq: u64,
    /// The highest seq each thread folder's sealed files name, so a seq is never handed out
    /// twice even when the index has lost the thread.
    floors: HashMap<String, u64>,
}

impl Project {
    /// Opens a project for writing, creating its folder and index on first use.
    pub(crate) fn open(dir: PathBuf, id: &str, owner: Owner) -> Result<Self> {
        perms::ensure_dir(&dir, owner)?;
        let conn = open_index(&dir)?;
        conn.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('project_id', ?1)",
            [id],
        )?;
        Self::finish(dir, id.to_owned(), conn, owner)
    }

    /// Searches a project's `index.sqlite` read-only without running recovery, returning
    /// `(bm25_score, hit)` pairs for relevance-preserving cross-project merging.
    pub(crate) fn search_readonly_ranked(
        dir: &Path,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(f64, SearchHit)>> {
        let index = dir.join(INDEX);
        if !index.is_file() {
            return Ok(Vec::new());
        }
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&index, flags)?;
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        let id: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key = 'project_id'", [], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(id) = id else {
            return Ok(Vec::new());
        };
        let has_fts: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'search_fts'",
                [],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if !has_fts {
            return Ok(Vec::new());
        }
        search::search_project_ranked(&conn, &id, query, limit)
    }

    fn invalidate_projections(&self, dir: &str) {
        let proj_dir = self.dir.join("projections").join(dir);
        if proj_dir.is_dir() {
            let _ = std::fs::remove_dir_all(&proj_dir);
        }
    }

    /// Opens a project folder found on disk, naming it from its index. `None` when the folder
    /// never got as far as recording its project id, so it holds no records.
    pub(crate) fn open_existing(dir: PathBuf, owner: Owner) -> Result<Option<Self>> {
        if !dir.join(INDEX).is_file() {
            return Ok(None);
        }
        let conn = open_index(&dir)?;
        let id: Option<String> = conn
            .query_row("SELECT value FROM meta WHERE key = 'project_id'", [], |r| {
                r.get(0)
            })
            .optional()?;
        id.map(|id| Self::finish(dir, id, conn, owner)).transpose()
    }

    fn finish(dir: PathBuf, id: String, conn: Connection, owner: Owner) -> Result<Self> {
        let mut project = Project {
            id,
            dir,
            conn,
            owner,
            threads: HashMap::new(),
            tmp_seq: 0,
            floors: HashMap::new(),
        };
        project.recover()?;
        project.load()?;
        project.backfill_search_if_needed()?;
        Ok(project)
    }

    fn live_path(&self, dir: &str, first: u64) -> PathBuf {
        self.dir
            .join("live")
            .join(dir)
            .join(format!("{}.seg", pad(first)))
    }

    fn blob_dir(&self, hash: &str) -> PathBuf {
        self.dir.join("blobs").join(&hash[..2])
    }

    fn tmp_path(&mut self) -> PathBuf {
        self.tmp_seq += 1;
        self.dir.join("tmp").join(format!("{}.part", self.tmp_seq))
    }

    /// Makes `parent/child` an owner-only folder, and `parent` too.
    fn ensure_sub(&self, parent: &str, child: &str) -> Result<PathBuf> {
        let base = self.dir.join(parent);
        perms::ensure_dir(&base, self.owner)?;
        let dir = base.join(child);
        perms::ensure_dir(&dir, self.owner)?;
        Ok(dir)
    }

    // ---- recovery ----------------------------------------------------------------------

    /// Crash recovery: clears `tmp/`, finishes or undoes half-done seals, truncates torn
    /// frames, drops index rows past them, re-indexes frames that have no row, and moves each
    /// thread's `next_seq` past every indexed seq.
    fn recover(&mut self) -> Result<()> {
        let tmp = self.dir.join("tmp");
        match std::fs::remove_dir_all(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        perms::ensure_dir(&tmp, self.owner)?;
        for (dir, first, path) in list_named(&self.dir.join("live"), parse_live)? {
            self.recover_segment(&dir, first, &path)?;
        }
        for (dir, (first, last), path) in list_named(&self.dir.join("sealed"), parse_sealed)? {
            let floor = self.floors.entry(dir.clone()).or_insert(0);
            *floor = (*floor).max(last);
            self.recover_sealed(&dir, first, last, &path)?;
        }
        self.recover_missing_live()?;
        // Never reuse a seq a receipt may already have handed out: keep the committed counter
        // when it is ahead (rows lost past a truncation), take the indexed maximum when it is
        // behind (frames synced but never committed).
        self.conn.execute(
            "UPDATE threads SET next_seq = MAX(next_seq,
                 COALESCE((SELECT MAX(seq) FROM records r WHERE r.thread_key = threads.thread_key), 0) + 1)",
            [],
        )?;
        Ok(())
    }

    fn recover_segment(&mut self, dir: &str, first: u64, seg: &Path) -> Result<()> {
        let sealed_dir = self.dir.join("sealed").join(dir);
        if let Some((zst, last)) = find_sealed(&sealed_dir, first)? {
            let stored = std::fs::read(&zst)?;
            let raw = zstd::stream::decode_all(&stored[..]).unwrap_or_default();
            refuse_newer(&raw, &zst)?;
            let parsed = parse_frames(&raw, &frame::scan(&raw).frames);
            if !parsed.0.is_empty() {
                // The seal got as far as its rename: finish it.
                self.index_sealed(dir, first, (last, stored.len() as u64), &zst, &raw, &parsed)?;
                std::fs::remove_file(seg)?;
                return Ok(());
            }
            // No record in it: the seal was cut short. Its bytes were made from the live `.seg`,
            // which is still here and is recovered below, so nothing is lost with it. Its name
            // still says seqs up to `last` were written: keep that floor, since the sealed
            // listing that sets floors runs after this and will no longer see the file.
            let floor = self.floors.entry(dir.to_owned()).or_insert(0);
            *floor = (*floor).max(last);
            std::fs::remove_file(&zst)?;
        }
        let bytes = std::fs::read(seg)?;
        refuse_newer(&bytes, seg)?;
        let scan = frame::scan(&bytes);
        let whole = scan.valid_end == bytes.len() as u64;
        let (records, all) = parse_frames(&bytes, &scan.frames);
        if !all || (!whole && !frame::torn_tail(&bytes, scan.valid_end)) {
            // Damage in the middle, not a write that never finished: keep everything.
            return self.quarantine(dir, first, seg, &bytes);
        }
        if !whole {
            // A torn write never reached the index (frames are synced before their commit), so
            // a committed row past the cut means acknowledged bytes are going: keep a copy. So
            // does any tail not shaped like one cut frame. Only zero fill never needs one.
            let tail = &bytes[scan.valid_end as usize..];
            let keep = scan.valid_end > 0
                && !frame::zero_fill(tail)
                && (self.indexed_from(dir, first, scan.valid_end)? || !frame::one_cut_frame(tail));
            if keep {
                self.keep_copy(dir, first, seg, &bytes)?;
            }
            let file = perms::private_options().write(true).open(seg)?;
            file.set_len(scan.valid_end)?;
            file.sync_all()?;
        }
        if records.is_empty() {
            // Only a header, or a first frame that never finished: nothing was acknowledged.
            self.drop_segment_rows(dir, first)?;
            std::fs::remove_file(seg)?;
            return Ok(());
        }
        self.index_frames(dir, first, &records, scan.valid_end, None)
    }

    /// Whether a committed record of segment `first` starts at `offset` or later.
    fn indexed_from(&self, dir: &str, first: u64, offset: u64) -> Result<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM records r JOIN threads t ON t.thread_key = r.thread_key
                 WHERE t.dir = ?1 AND r.segment_first_seq = ?2 AND r.offset >= ?3 LIMIT 1",
                params![dir, first, offset],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Drops every index row of segment `first` of the thread in folder `dir`.
    fn drop_segment_rows(&mut self, dir: &str, first: u64) -> Result<()> {
        let tx = self.conn.transaction()?;
        delete_from(&tx, dir, first, 0)?;
        tx.execute(
            "DELETE FROM segments WHERE first_seq = ?2
             AND thread_key = (SELECT thread_key FROM threads WHERE dir = ?1)",
            params![dir, first],
        )?;
        tx.commit()?;
        self.invalidate_projections(dir);
        Ok(())
    }

    /// Copies a damaged segment to `quarantine/<thread_dir>/`, keeping the newest
    /// [`QUARANTINE_KEEP`] copies of the thread.
    fn keep_copy(&mut self, dir: &str, first: u64, seg: &Path, bytes: &[u8]) -> Result<()> {
        let name = format!("{}-{}.seg", pad(now_ms() as u64), pad(first));
        self.keep_named(dir, &name, seg, bytes)
    }

    /// Copies a sealed file that holds no readable record to quarantine, once: a copy already
    /// there is not made again on the next open.
    fn keep_sealed_copy(
        &mut self,
        dir: &str,
        (first, last): (u64, u64),
        zst: &Path,
        stored: &[u8],
    ) -> Result<()> {
        let suffix = format!("-{}-{}.zst", pad(first), pad(last));
        let copied = std::fs::read_dir(self.dir.join("quarantine").join(dir)).is_ok_and(|rd| {
            rd.flatten()
                .any(|e| e.file_name().to_string_lossy().ends_with(&suffix))
        });
        if copied {
            return Ok(());
        }
        let name = format!("{}{suffix}", pad(now_ms() as u64));
        self.keep_named(dir, &name, zst, stored)
    }

    /// Writes `bytes` as `quarantine/<dir>/<name>`, keeping the newest [`QUARANTINE_KEEP`]
    /// copies of the thread. Names start with the time, so they sort oldest first.
    fn keep_named(&mut self, dir: &str, name: &str, seg: &Path, bytes: &[u8]) -> Result<()> {
        let qdir = self.ensure_sub("quarantine", dir)?;
        let tmp = self.tmp_path();
        perms::write_atomic(&tmp, &qdir, name, bytes)?;
        tracing::warn!(segment = %seg.display(), copy = %qdir.join(name).display(), "context: damaged segment copied to quarantine");
        let mut copies: Vec<PathBuf> = std::fs::read_dir(&qdir)?
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<_>>()?;
        copies.sort();
        let excess = copies.len().saturating_sub(QUARANTINE_KEEP);
        for old in &copies[..excess] {
            std::fs::remove_file(old)?;
        }
        Ok(())
    }

    /// A live segment damaged in the middle: a copy goes to `quarantine/<dir>/`, and the live
    /// file is rebuilt from every frame that is still whole, so intact records stay readable.
    fn quarantine(&mut self, dir: &str, first: u64, seg: &Path, bytes: &[u8]) -> Result<()> {
        self.keep_copy(dir, first, seg, bytes)?;
        let (salvaged, _) = parse_frames(bytes, &frame::salvage(bytes));
        let mut rebuilt = frame::header().to_vec();
        let mut records = Vec::with_capacity(salvaged.len());
        for (f, rec) in salvaged {
            let start = f.offset as usize;
            let moved = frame::Frame {
                offset: rebuilt.len() as u64,
                len: f.len,
            };
            rebuilt.extend_from_slice(&bytes[start..start + (FRAME_HEAD + f.len as u64) as usize]);
            records.push((moved, rec));
        }
        // Offsets move: drop the old rows first, so a crash here leaves the damaged file to
        // quarantine again rather than rows pointing into the rebuilt one.
        self.drop_segment_rows(dir, first)?;
        if records.is_empty() {
            std::fs::remove_file(seg)?;
            return Ok(());
        }
        let live_dir = self.ensure_sub("live", dir)?;
        let tmp = self.tmp_path();
        perms::write_atomic(&tmp, &live_dir, &format!("{}.seg", pad(first)), &rebuilt)?;
        self.index_frames(dir, first, &records, rebuilt.len() as u64, None)
    }

    /// Indexes a finished `.zst`. The file is never rewritten, so its offsets stay valid: a
    /// whole frame that is not a record is left out of the index, and a copy of the segment
    /// goes to quarantine.
    fn index_sealed(
        &mut self,
        dir: &str,
        first: u64,
        sealed: (u64, u64),
        zst: &Path,
        raw: &[u8],
        (records, all): &Parsed,
    ) -> Result<()> {
        if !all {
            self.keep_copy(dir, first, zst, raw)?;
        }
        self.index_frames(dir, first, records, raw.len() as u64, Some(sealed))
    }

    /// A sealed file the index does not know (an index rolled back or lost): index it, so its
    /// records read again. A newer format refuses the project. A file with no readable record
    /// is copied to quarantine once and left for its floor to guard.
    fn recover_sealed(&mut self, dir: &str, first: u64, last: u64, zst: &Path) -> Result<()> {
        let known: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM segments s JOIN threads t ON t.thread_key = s.thread_key
                 WHERE t.dir = ?1 AND s.first_seq = ?2 AND s.state = 'sealed'",
                params![dir, first],
                |r| r.get(0),
            )
            .optional()?;
        if known.is_some() {
            return Ok(());
        }
        let stored = std::fs::read(zst)?;
        let raw = zstd::stream::decode_all(&stored[..]).unwrap_or_default();
        refuse_newer(&raw, zst)?;
        let parsed = parse_frames(&raw, &frame::scan(&raw).frames);
        if parsed.0.is_empty() {
            // Nothing to index: keep a copy, and leave the file for its name's floor to guard.
            return self.keep_sealed_copy(dir, (first, last), zst, &stored);
        }
        self.index_sealed(dir, first, (last, stored.len() as u64), zst, &raw, &parsed)
    }

    /// Index rows that say `live` for a `.seg` that is gone. When its seal's unlink survived a
    /// power loss its index update did not, `recover_sealed` has already pointed the rows at
    /// the sealed file, so what is left here has no bytes anywhere: drop it.
    fn recover_missing_live(&mut self) -> Result<()> {
        let rows: Vec<(String, u64)> = {
            let mut stmt = self.conn.prepare(
                "SELECT t.dir, s.first_seq FROM segments s JOIN threads t
                   ON t.thread_key = s.thread_key WHERE s.state = 'live'",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (dir, first) in rows {
            if !self.live_path(&dir, first).exists() {
                tracing::warn!(thread_dir = %dir, first, "context: a live segment is missing; dropping its rows");
                self.drop_segment_rows(&dir, first)?;
            }
        }
        Ok(())
    }

    /// Brings the index in line with one segment's records, `raw_len` bytes long. `sealed` is
    /// `(last_seq, stored bytes)` when the bytes come from a finished `.zst`.
    fn index_frames(
        &mut self,
        dir: &str,
        first: u64,
        records: &[(frame::Frame, Record)],
        raw_len: u64,
        sealed: Option<(u64, u64)>,
    ) -> Result<()> {
        let (state, last, stored) = match sealed {
            Some((last, stored)) => ("sealed", Some(last), stored),
            None => ("live", None, raw_len),
        };
        let now = now_ms();
        let blobs_root = self.dir.join("blobs");
        let tx = self.conn.transaction()?;
        let mut touched = BTreeSet::new();
        for (f, rec) in records {
            let key = rec.thread_key.as_str();
            tx.execute(
                "INSERT OR IGNORE INTO threads
                 (thread_key, dir, workflow_id, thread_id, stage_id, next_seq, created_ms, last_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?6)",
                params![
                    key,
                    dir,
                    rec.workflow_id,
                    rec.thread_id,
                    rec.stage_id,
                    rec.at_ms
                ],
            )?;
            tx.execute(
                "UPDATE threads SET last_ms = MAX(last_ms, ?2) WHERE thread_key = ?1",
                params![key, rec.at_ms],
            )?;
            tx.execute(
                "INSERT INTO segments (thread_key, first_seq, last_seq, state, bytes_raw, bytes_stored)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (thread_key, first_seq) DO UPDATE SET last_seq = excluded.last_seq,
                     state = excluded.state, bytes_raw = excluded.bytes_raw,
                     bytes_stored = excluded.bytes_stored",
                params![key, first, last, state, raw_len, stored],
            )?;
            let added = tx.execute(
                "INSERT OR IGNORE INTO records (thread_key, seq, kind, at_ms, turn_id, attempt_id,
                 call_id, segment_first_seq, offset, len) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![
                    key,
                    rec.seq,
                    rec.kind,
                    rec.at_ms,
                    rec.turn_id,
                    rec.attempt_id,
                    rec.call_id,
                    first,
                    f.offset,
                    f.len
                ],
            )?;
            // A frame that was synced but never committed: count its blobs back in.
            let refs = if added == 1 {
                search::index_record(&tx, rec)?;
                blob_refs(&rec.data)
            } else {
                BTreeMap::new()
            };
            for (hash, bytes) in refs {
                let path = blobs_root.join(&hash[..2]).join(format!("{hash}.zst"));
                let stored = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                tx.execute(
                    "INSERT OR IGNORE INTO blobs (hash, bytes, stored_bytes, refs, created_ms)
                     VALUES (?1, ?2, ?3, 0, ?4)",
                    params![hash, bytes, stored, now],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO record_blobs (thread_key, seq, hash) VALUES (?1, ?2, ?3)",
                    params![key, rec.seq, hash],
                )?;
                touched.insert(hash);
            }
        }
        delete_from(&tx, dir, first, raw_len)?;
        recount(&tx, &touched)?;
        tx.commit()?;
        self.invalidate_projections(dir);
        Ok(())
    }

    /// Loads threads and live segments into memory.
    fn load(&mut self) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT t.thread_key, t.dir, t.workflow_id, t.thread_id, t.stage_id, t.next_seq,
                    t.created_ms, t.last_ms, s.first_seq, s.bytes_raw
             FROM threads t LEFT JOIN segments s
               ON s.thread_key = t.thread_key AND s.state = 'live'",
        )?;
        let rows = stmt.query_map([], |r| {
            let first: Option<u64> = r.get(8)?;
            let len: Option<u64> = r.get(9)?;
            Ok((
                ThreadKey::from_stored(r.get(0)?),
                ThreadState {
                    dir: r.get(1)?,
                    workflow_id: r.get(2)?,
                    thread_id: r.get(3)?,
                    stage_id: r.get(4)?,
                    next_seq: r.get(5)?,
                    created_ms: r.get(6)?,
                    last_ms: r.get(7)?,
                    live: first
                        .zip(len)
                        .map(|(first_seq, len)| LiveSeg { first_seq, len }),
                },
            ))
        })?;
        self.threads = rows.collect::<rusqlite::Result<_>>()?;
        for t in self.threads.values_mut() {
            let floor = self.floors.get(&t.dir).copied().unwrap_or(0);
            t.next_seq = t.next_seq.max(floor + 1);
        }
        Ok(())
    }

    // ---- writing -----------------------------------------------------------------------

    /// Writes a batch. The outer error means nothing in the batch is committed (the caller
    /// drops this project so the next open recovers it); inner errors refuse one record.
    pub(crate) fn write(
        &mut self,
        drafts: Vec<(Record, Option<String>)>,
    ) -> Result<Vec<Result<Receipt>>> {
        let mut batch = Batch::default();
        let results: Vec<Result<Receipt>> = drafts
            .into_iter()
            .map(|(record, worktree)| self.prepare(record, worktree.as_deref(), &mut batch))
            .collect::<Result<Vec<_>>>()?;
        for append in batch.appends.values() {
            let dir = self.ensure_sub("live", &append.dir)?;
            let path = dir.join(format!("{}.seg", pad(append.first_seq)));
            let mut file = perms::private_options()
                .append(true)
                .create(append.new)
                .open(&path)?;
            file.write_all(&append.buf)?;
            file.sync_data()?;
            if append.new {
                perms::sync_dir(&dir)?;
            }
        }
        self.commit(&batch)?;
        Ok(results)
    }

    /// Redacts one record, moves its large values to blobs, numbers it and frames it. The
    /// outer error fails the whole batch (a blob that cannot be written); the inner one only
    /// this record.
    fn prepare(
        &mut self,
        record: Record,
        worktree: Option<&str>,
        batch: &mut Batch,
    ) -> Result<Result<Receipt>> {
        // Redaction first: before a seq, a hash or any byte on disk.
        let mut record = redact_record(record, worktree);
        let Value::Object(data) = &mut record.data else {
            return Ok(Err(ContextError::Invalid(
                "data must be a JSON object".into(),
            )));
        };
        let mut hashes = BTreeSet::new();
        for field in BLOB_FIELDS {
            let Some(value) = data.get_mut(field) else {
                continue;
            };
            let (text, json): (Cow<'_, str>, bool) = match &*value {
                Value::String(s) => (Cow::Borrowed(s.as_str()), false),
                other => (Cow::Owned(other.to_string()), true),
            };
            // A producer's own `{"$blob": …}` would pass for a reference: store it as a blob
            // too, so every stub in a record is one the writer made.
            if text.len() < BLOB_MIN && !is_stub(value) {
                continue;
            }
            let (hash, stub) = self.put_blob(&text, json, &mut batch.new_blobs)?;
            *value = stub;
            hashes.insert(hash);
        }
        let key = record.thread_key.clone();
        let floors = &self.floors;
        let thread = self
            .threads
            .entry(key.clone())
            .or_insert_with(|| ThreadState {
                dir: thread_dir_name(&key),
                workflow_id: record.workflow_id.clone(),
                thread_id: record.thread_id.clone(),
                stage_id: record.stage_id.clone(),
                next_seq: floors.get(&thread_dir_name(&key)).copied().unwrap_or(0) + 1,
                created_ms: record.at_ms,
                last_ms: record.at_ms,
                live: None,
            });
        record.seq = thread.next_seq;
        let body = serde_json::to_vec(&record)?;
        if body.len() > MAX_BODY {
            return Ok(Err(ContextError::TooLarge(body.len())));
        }
        thread.next_seq += 1;
        thread.last_ms = record.at_ms;
        let new = thread.live.is_none();
        let live = thread.live.get_or_insert(LiveSeg {
            first_seq: record.seq,
            len: HEADER_LEN,
        });
        let append = batch.appends.entry(key.clone()).or_insert_with(|| Append {
            dir: thread.dir.clone(),
            first_seq: live.first_seq,
            new,
            len_after: live.len,
            buf: if new {
                frame::header().to_vec()
            } else {
                Vec::new()
            },
        });
        let framed = frame::encode(&body);
        let offset = live.len;
        live.len += framed.len() as u64;
        append.len_after = live.len;
        append.buf.extend_from_slice(&framed);
        let seq = record.seq;
        batch.rows.push(Row {
            key: key.clone(),
            seq,
            kind: record.kind.clone(),
            at_ms: record.at_ms,
            turn_id: record.turn_id.clone(),
            attempt_id: record.attempt_id.clone(),
            call_id: record.call_id.clone(),
            first_seq: live.first_seq,
            offset,
            len: body.len() as u32,
            hashes,
            record,
        });
        Ok(Ok(Receipt {
            project_id: self.id.clone(),
            thread_key: key,
            seq,
        }))
    }

    /// Stores one large value as a blob (once per distinct hash) and returns its stub.
    fn put_blob(
        &mut self,
        text: &str,
        json: bool,
        new_blobs: &mut BTreeMap<String, (usize, usize)>,
    ) -> Result<(String, Value)> {
        let kept = cut(text, BLOB_CAP);
        let hash = sha256_hex(kept.as_bytes());
        let known = new_blobs.contains_key(&hash)
            || self
                .conn
                .query_row("SELECT 1 FROM blobs WHERE hash = ?1", [&hash], |_| Ok(()))
                .optional()?
                .is_some();
        if !known {
            let packed = compress(kept.as_bytes())?;
            let dir = self.ensure_sub("blobs", &hash[..2])?;
            let tmp = self.tmp_path();
            perms::write_atomic(&tmp, &dir, &format!("{hash}.zst"), &packed)?;
            new_blobs.insert(hash.clone(), (kept.len(), packed.len()));
        }
        let mut stub = json!({
            "$blob": format!("sha256:{hash}"),
            "bytes": text.len(),
            "head": kept.chars().take(HEAD_CHARS).collect::<String>(),
        });
        if kept.len() < text.len() {
            stub["truncated_bytes"] = json!(text.len() - kept.len());
        }
        if json {
            stub["enc"] = json!("json");
        }
        Ok((hash, stub))
    }

    fn commit(&mut self, batch: &Batch) -> Result<()> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        for (key, append) in &batch.appends {
            let t = &self.threads[key];
            tx.execute(
                "INSERT INTO threads (thread_key, dir, workflow_id, thread_id, stage_id, next_seq,
                 created_ms, last_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (thread_key) DO UPDATE SET next_seq = excluded.next_seq,
                     last_ms = excluded.last_ms",
                params![
                    key.as_str(),
                    t.dir,
                    t.workflow_id,
                    t.thread_id,
                    t.stage_id,
                    t.next_seq,
                    t.created_ms,
                    t.last_ms
                ],
            )?;
            tx.execute(
                "INSERT INTO segments (thread_key, first_seq, last_seq, state, bytes_raw, bytes_stored)
                 VALUES (?1, ?2, NULL, 'live', ?3, ?3)
                 ON CONFLICT (thread_key, first_seq) DO UPDATE SET bytes_raw = excluded.bytes_raw,
                     bytes_stored = excluded.bytes_stored",
                params![key.as_str(), append.first_seq, append.len_after],
            )?;
        }
        for (hash, (bytes, stored)) in &batch.new_blobs {
            tx.execute(
                "INSERT OR IGNORE INTO blobs (hash, bytes, stored_bytes, refs, created_ms)
                 VALUES (?1, ?2, ?3, 0, ?4)",
                params![hash, bytes, stored, now],
            )?;
        }
        let mut touched = BTreeSet::new();
        for row in &batch.rows {
            tx.execute(
                "INSERT INTO records (thread_key, seq, kind, at_ms, turn_id, attempt_id, call_id,
                 segment_first_seq, offset, len) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![
                    row.key.as_str(),
                    row.seq,
                    row.kind,
                    row.at_ms,
                    row.turn_id,
                    row.attempt_id,
                    row.call_id,
                    row.first_seq,
                    row.offset,
                    row.len
                ],
            )?;
            search::index_record(&tx, &row.record)?;
            for hash in &row.hashes {
                tx.execute(
                    "INSERT OR IGNORE INTO record_blobs (thread_key, seq, hash) VALUES (?1, ?2, ?3)",
                    params![row.key.as_str(), row.seq, hash],
                )?;
                touched.insert(hash.clone());
            }
        }
        recount(&tx, &touched)?;
        tx.commit()?;
        Ok(())
    }

    // ---- sealing -----------------------------------------------------------------------

    fn take_sealable(&mut self, due: impl Fn(&LiveSeg, i64) -> bool) -> Vec<Sealable> {
        self.threads
            .iter_mut()
            .filter_map(|(key, t)| {
                let ready = t.live.as_ref().is_some_and(|l| due(l, t.last_ms));
                let live = if ready { t.live.take() } else { None };
                live.map(|l| (key.clone(), t.dir.clone(), t.next_seq - 1, l))
            })
            .collect()
    }

    fn seal_each(&mut self, due: impl Fn(&LiveSeg, i64) -> bool) -> Result<usize> {
        let ready = self.take_sealable(due);
        let count = ready.len();
        for (key, dir, last, live) in ready {
            self.seal(&key, &dir, last, live)?;
        }
        Ok(count)
    }

    /// Seals every live segment that has passed `seal_bytes`.
    pub(crate) fn seal_full(&mut self, seal_bytes: u64) -> Result<usize> {
        self.seal_each(|live, _| live.len >= seal_bytes)
    }

    /// Seals every live segment whose thread has not been written for `idle_ms`.
    pub(crate) fn seal_idle(&mut self, now: i64, idle_ms: i64) -> Result<usize> {
        self.seal_each(|_, last| now - last >= idle_ms)
    }

    /// Seals everything, when the project is closed.
    pub(crate) fn seal_all(&mut self) -> Result<usize> {
        self.seal_each(|_, _| true)
    }

    /// When the next live segment falls idle, in ms since the epoch.
    pub(crate) fn next_idle(&self, idle_ms: i64) -> Option<i64> {
        self.threads
            .values()
            .filter(|t| t.live.is_some())
            .map(|t| t.last_ms + idle_ms)
            .min()
    }

    /// Compresses a live segment to `sealed/`, points the index at it, then drops the `.seg`.
    fn seal(&mut self, key: &ThreadKey, dir: &str, last: u64, live: LiveSeg) -> Result<()> {
        let seg = self.live_path(dir, live.first_seq);
        let raw = std::fs::read(&seg)?;
        let packed = compress(&raw)?;
        let sealed_dir = self.ensure_sub("sealed", dir)?;
        let tmp = self.tmp_path();
        let name = format!("{}-{}.zst", pad(live.first_seq), pad(last));
        perms::write_atomic(&tmp, &sealed_dir, &name, &packed)?;
        self.conn.execute(
            "UPDATE segments SET state = 'sealed', last_seq = ?3, bytes_raw = ?4, bytes_stored = ?5
             WHERE thread_key = ?1 AND first_seq = ?2",
            params![key.as_str(), live.first_seq, last, raw.len(), packed.len()],
        )?;
        std::fs::remove_file(&seg)?;
        Ok(())
    }

    // ---- reading -----------------------------------------------------------------------

    /// One record by `(thread_key, seq)`.
    pub(crate) fn read(&self, key: &ThreadKey, seq: u64, cache: &mut SegCache) -> Result<Record> {
        let (first, offset, len, last): (u64, u64, u32, Option<u64>) = self
            .conn
            .query_row(
                "SELECT r.segment_first_seq, r.offset, r.len, s.last_seq
                 FROM records r JOIN segments s
                   ON s.thread_key = r.thread_key AND s.first_seq = r.segment_first_seq
                 WHERE r.thread_key = ?1 AND r.seq = ?2",
                params![key.as_str(), seq],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or(ContextError::NotFound)?;
        let dir = thread_dir_name(key);
        // A live segment has no last seq yet; a sealed one is named by both ends.
        let bytes = match last {
            None => Arc::new(std::fs::read(self.live_path(&dir, first))?),
            Some(last) => {
                let path = self.dir.join("sealed").join(&dir).join(format!(
                    "{}-{}.zst",
                    pad(first),
                    pad(last)
                ));
                match cache {
                    Some((cached, bytes)) if *cached == path => bytes.clone(),
                    _ => {
                        let raw = Arc::new(decompress(&std::fs::read(&path)?, &path)?);
                        *cache = Some((path, raw.clone()));
                        raw
                    }
                }
            }
        };
        let body = frame::body_at(&bytes, offset, len)?;
        let rec: Record = serde_json::from_slice(body)?;
        // The CRC proves the bytes; this proves they are the record the index asked for.
        if rec.seq != seq || rec.thread_key != *key {
            return Err(ContextError::Corrupt(format!(
                "the index points {key}:{seq} at {}:{}",
                rec.thread_key, rec.seq
            )));
        }
        Ok(rec)
    }

    /// A blob's bytes by `sha256:<hex>`, checked against the hash. Never wrong bytes.
    pub(crate) fn blob(&self, hash_ref: &str) -> Result<Vec<u8>> {
        let hash = blob_hash(hash_ref)
            .ok_or_else(|| ContextError::Invalid(format!("`{hash_ref}` is not a blob hash")))?;
        let path = self.blob_dir(hash).join(format!("{hash}.zst"));
        let stored = match std::fs::read(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(ContextError::NotFound)
            }
            other => other?,
        };
        let raw = decompress(&stored, &path)?;
        if sha256_hex(&raw) != hash.to_ascii_lowercase() {
            return Err(ContextError::Corrupt(format!(
                "blob {hash} does not match its hash"
            )));
        }
        Ok(raw)
    }

    // ---- search, reindex, projections & recall -----------------------------------------

    /// One-time FTS5 backfill for projects created before `search_meta`/`search_fts` existed.
    fn backfill_search_if_needed(&mut self) -> Result<()> {
        let done: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'fts_backfilled'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if done.as_deref() == Some("1") {
            return Ok(());
        }
        let has_records: bool = self
            .conn
            .query_row("SELECT EXISTS(SELECT 1 FROM records LIMIT 1)", [], |r| {
                r.get(0)
            })
            .unwrap_or(false);
        let has_indexed: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM search_meta LIMIT 1)",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if has_records && !has_indexed {
            let mut cache = None;
            let _ = self.reindex_search(&mut cache)?;
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('fts_backfilled', '1')",
            [],
        )?;
        Ok(())
    }

    pub(crate) fn clear_search_index(&mut self) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM search_fts", [])?;
        tx.execute("DELETE FROM search_meta", [])?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn list_record_keys(&self) -> Result<Vec<(String, u64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT thread_key, seq FROM records ORDER BY thread_key ASC, seq ASC")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u64>(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub(crate) fn index_record_batch(
        &mut self,
        batch: &[(String, u64)],
        cache: &mut SegCache,
    ) -> Result<usize> {
        let mut loaded = Vec::with_capacity(batch.len());
        for (raw_key, seq) in batch {
            let key = ThreadKey::from_stored(raw_key.clone());
            if let Ok(rec) = self.read(&key, *seq, cache) {
                loaded.push(rec);
            }
        }
        if loaded.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        for rec in &loaded {
            search::index_record(&tx, rec)?;
        }
        tx.commit()?;
        Ok(loaded.len())
    }

    /// Rebuilds the entire FTS5 search index for this project directly from its on-disk
    /// live and sealed segment files (source of truth).
    pub(crate) fn reindex_search(&mut self, cache: &mut SegCache) -> Result<usize> {
        let keys_seqs = self.list_record_keys()?;
        self.clear_search_index()?;
        let mut total = 0usize;
        for chunk in keys_seqs.chunks(256) {
            total += self.index_record_batch(chunk, cache)?;
        }
        Ok(total)
    }

    pub(crate) fn list_threads(&self, limit: usize) -> Result<Vec<ThreadSummary>> {
        let limit = limit.clamp(1, 200) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT thread_key, workflow_id, thread_id, stage_id, next_seq, created_ms, last_ms
             FROM threads
             ORDER BY last_ms DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit], |r| {
            let next_seq: u64 = r.get(4)?;
            Ok(ThreadSummary {
                project_id: self.id.clone(),
                thread_key: r.get(0)?,
                workflow_id: r.get(1)?,
                thread_id: r.get(2)?,
                stage_id: r.get(3)?,
                record_count: next_seq.saturating_sub(1),
                created_ms: r.get(5)?,
                last_ms: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn highest_seq(&self, key: &ThreadKey) -> Result<u64> {
        let max_seq: Option<u64> = self
            .conn
            .query_row(
                "SELECT MAX(seq) FROM records WHERE thread_key = ?1",
                [key.as_str()],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok(max_seq.unwrap_or(0))
    }

    pub(crate) fn read_thread_after(
        &self,
        key: &ThreadKey,
        after_seq: u64,
        limit: usize,
        cache: &mut SegCache,
    ) -> Result<Vec<Record>> {
        let seqs: Vec<u64> = {
            let mut stmt = self.conn.prepare(
                "SELECT seq FROM records WHERE thread_key = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
            )?;
            let rows = stmt.query_map(
                params![key.as_str(), after_seq, limit.clamp(1, 2_000) as i64],
                |r| r.get::<_, u64>(0),
            )?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut out = Vec::with_capacity(seqs.len());
        for seq in seqs {
            out.push(self.read(key, seq, cache)?);
        }
        Ok(out)
    }

    /// Builds or incrementally updates one materialized projection for `key`.
    pub(crate) fn build_projection(
        &mut self,
        key: &ThreadKey,
        kind: ProjectionKind,
        rebuild: bool,
        cache: &mut SegCache,
    ) -> Result<Value> {
        let highest = self.highest_seq(key)?;
        if highest == 0 {
            return Err(ContextError::NotFound);
        }
        let dir_name = thread_dir_name(key);
        let proj_dir = self.ensure_sub("projections", &dir_name)?;
        let file_name = kind.file_name();
        let file_path = proj_dir.join(file_name);

        let (start_after, existing) = if !rebuild {
            if let Some((last_seq, cached)) = projections::load_cached(&file_path, kind) {
                if last_seq >= highest {
                    return Ok(cached);
                }
                (last_seq, Some(cached))
            } else {
                (0, None)
            }
        } else {
            (0, None)
        };

        let mut records = Vec::new();
        let mut cursor = start_after;
        loop {
            let page = self.read_thread_after(key, cursor, 1_000, cache)?;
            if page.is_empty() {
                break;
            }
            cursor = page.last().map_or(cursor, |r| r.seq);
            records.extend(page);
            if cursor >= highest {
                break;
            }
        }
        let updated = projections::apply_projection(
            &self.id,
            key.as_str(),
            kind,
            existing,
            &records,
            now_ms(),
        );
        let tmp = self.tmp_path();
        projections::save_cached(&tmp, &proj_dir, file_name, &updated)?;
        Ok(updated)
    }

    /// Recalls structured context for `thread_key` (or the latest thread in this project),
    /// walking parent/preceding threads up to [`MAX_CHAIN_DEPTH`] with tiered detail.
    pub(crate) fn recall(
        &mut self,
        thread_key: Option<&str>,
        include_parent: bool,
        cache: &mut SegCache,
    ) -> Result<RecallResult> {
        let threads = self.list_threads(50)?;
        let ordered: Vec<String> = threads.iter().map(|t| t.thread_key.clone()).collect();
        let start_key = match thread_key.filter(|k| !k.trim().is_empty()) {
            Some(k) => {
                let requested = k.trim();
                let exact = ThreadKey::from_stored(requested.to_owned());
                if self.highest_seq(&exact)? > 0 {
                    requested.to_owned()
                } else {
                    // Staged workflow runs are stored as `w:<workflow_id>:<stage>`; resolve a
                    // `w:<workflow_id>` query to the most recent stage thread for that workflow.
                    let prefix = format!("{requested}:");
                    match ordered.iter().find(|t| t.starts_with(&prefix)) {
                        Some(matched) => matched.clone(),
                        None => requested.to_owned(),
                    }
                }
            }
            None => match ordered.first() {
                Some(latest) => latest.clone(),
                None => {
                    return Ok(RecallResult {
                        project_id: self.id.clone(),
                        thread_key: None,
                        chain: Vec::new(),
                        markdown: projections::format_recall_markdown(&self.id, &[]),
                    });
                }
            },
        };

        let mut visited = std::collections::HashSet::new();
        let mut current = Some(start_key.clone());
        let mut chain = Vec::new();
        let mut depth = 0usize;

        while let Some(key_str) = current.take() {
            if depth >= MAX_CHAIN_DEPTH || !visited.insert(key_str.clone()) {
                break;
            }
            let key = ThreadKey::from_stored(key_str.clone());
            if self.highest_seq(&key)? == 0 {
                break;
            }
            if depth == 0 {
                let snap_val =
                    self.build_projection(&key, ProjectionKind::ContextSnapshot, false, cache)?;
                let dec_val =
                    self.build_projection(&key, ProjectionKind::Decisions, false, cache)?;
                let snap: ContextSnapshot = serde_json::from_value(snap_val)?;
                let dec: DecisionsProjection = serde_json::from_value(dec_val)?;
                let parent_hint = snap.session.parent_thread_key.clone();
                chain.push(RecallChainEntry {
                    depth,
                    detail: "full".to_owned(),
                    thread_key: key_str.clone(),
                    snapshot: Some(snap),
                    decisions: Some(dec),
                    summary: None,
                });
                if include_parent {
                    current = projections::next_chain_key(
                        &key_str,
                        parent_hint.as_deref(),
                        &ordered,
                        &visited,
                    );
                }
            } else {
                let sum_val = self.build_projection(&key, ProjectionKind::Summary, false, cache)?;
                let sum: SummaryProjection = serde_json::from_value(sum_val)?;
                let parent_hint = sum.parent_thread_key.clone();
                chain.push(RecallChainEntry {
                    depth,
                    detail: if depth == 1 { "compact" } else { "oneliner" }.to_owned(),
                    thread_key: key_str.clone(),
                    snapshot: None,
                    decisions: None,
                    summary: Some(sum),
                });
                if include_parent {
                    current = projections::next_chain_key(
                        &key_str,
                        parent_hint.as_deref(),
                        &ordered,
                        &visited,
                    );
                }
            }
            depth += 1;
        }

        let markdown = projections::format_recall_markdown(&self.id, &chain);
        Ok(RecallResult {
            project_id: self.id.clone(),
            thread_key: Some(start_key),
            chain,
            markdown,
        })
    }
}

/// `<first_seq>.seg`.
fn parse_live(name: &str) -> Option<u64> {
    name.strip_suffix(".seg")?.parse().ok()
}

/// A segment's records with their frames, and whether every whole frame was one.
type Parsed = (Vec<(frame::Frame, Record)>, bool);

/// The records among whole frames, each body parsed once (the frames' CRCs were checked when
/// they were found). `false` when some whole frame is not a record: a frame with a valid CRC
/// and a `{` body that is not one is damage, and goes to quarantine like any other.
fn parse_frames(bytes: &[u8], frames: &[frame::Frame]) -> Parsed {
    let records: Vec<(frame::Frame, Record)> = frames
        .iter()
        .filter_map(|f| {
            let start = (f.offset + FRAME_HEAD) as usize;
            let body = &bytes[start..start + f.len as usize];
            serde_json::from_slice::<Record>(body)
                .ok()
                .map(|rec| (*f, rec))
        })
        .collect();
    let all = records.len() == frames.len();
    (records, all)
}

/// Refuses a segment a newer Tamma wrote: it is never rewritten, truncated or deleted here, so
/// the project stays closed until that version opens it again. A damaged version field is
/// refused the same way, since it cannot be told from a newer one.
fn refuse_newer(bytes: &[u8], path: &Path) -> Result<()> {
    match frame::newer_version(bytes) {
        Some(v) => Err(ContextError::Unavailable(format!(
            "{} is segment format v{v}, newer than this build reads (v{}), or its header is damaged",
            path.display(),
            frame::VERSION
        ))),
        None => Ok(()),
    }
}

/// `<first_seq>-<last_seq>.zst`.
fn parse_sealed(name: &str) -> Option<(u64, u64)> {
    let (first, last) = name.strip_suffix(".zst")?.split_once('-')?;
    Some((first.parse().ok()?, last.parse().ok()?))
}

/// Every `<root>/<thread_dir>/<file>` whose name `parse` accepts. Other files and folders are
/// left alone.
fn list_named<T: Ord>(
    root: &Path,
    parse: fn(&str) -> Option<T>,
) -> Result<Vec<(String, T, PathBuf)>> {
    let mut out = Vec::new();
    for thread in read_dir_or_empty(root)? {
        if !thread.file_type()?.is_dir() {
            continue;
        }
        let dir = thread.file_name().to_string_lossy().into_owned();
        for file in read_dir_or_empty(&thread.path())? {
            if let Some(parsed) = parse(&file.file_name().to_string_lossy()) {
                out.push((dir.clone(), parsed, file.path()));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// The `.zst` a seal of the segment starting at `first` wrote, with its last seq.
fn find_sealed(sealed: &Path, first: u64) -> Result<Option<(PathBuf, u64)>> {
    let prefix = format!("{}-", pad(first));
    for entry in read_dir_or_empty(sealed)? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let last = name
            .strip_prefix(&prefix)
            .and_then(|n| n.strip_suffix(".zst"))
            .and_then(|n| n.parse().ok());
        if let Some(last) = last {
            return Ok(Some((entry.path(), last)));
        }
    }
    Ok(None)
}

fn read_dir_or_empty(dir: &Path) -> Result<Vec<std::fs::DirEntry>> {
    match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        other => Ok(other?.collect::<std::io::Result<_>>()?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_index_commits_with_synchronous_full() {
        let dir = tempfile::tempdir().unwrap();
        let conn = open_index(dir.path()).unwrap();
        let level: i64 = conn
            .pragma_query_value(None, "synchronous", |r| r.get(0))
            .unwrap();
        assert_eq!(level, 2, "FULL");
    }
}
