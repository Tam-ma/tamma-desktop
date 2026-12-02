//! Antigravity (`agy`) token usage, read from its own conversation databases on this computer.
//!
//! `agy` reports no token counts over ACP. It does keep them: every conversation is a SQLite
//! file (`<root>/conversations/<id>.db`) whose rows hold protobuf messages with the model and the
//! input, output, cache and thinking token counts of each model call:
//!
//! * `gen_metadata.data` — field 1 is the generation: usage in field 4, retries in field 17
//!   (each with its usage in field 2), model id in field 3, model names in fields 19 and 21, and
//!   the time in field 9 → 4;
//! * `steps.metadata` — usage in field 9, retries in field 28, model in field 24 (id in 1, names
//!   in 12 and 8), and the time in field 8 (or 1);
//! * `trajectory_metadata_blob.data` — field 2 is the conversation's time, used when a row has
//!   none.
//!
//! A usage message holds the model id (1), uncached input (2), output (3), cache writes (4),
//! cache reads (5), thinking (9), more output (10) and the response ids (11, 12, 7) that let the
//! same call seen in both tables count once. Output is the larger of field 3 and fields 9 + 10;
//! thinking is field 9 (never more than the output).
//!
//! **This is `agy`'s private on-disk format.** Everything here fails quietly: a database that is
//! locked, partly written, too large, in another shape or simply not a conversation (such as the
//! `conversation_summaries.db` index) gives no records and never an error. Files are opened
//! read-only (`query_only`), no link is ever followed (not a folder from the home folder down, not
//! the database and not its WAL), every read is bounded, and nothing read here leaves this
//! computer.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::OpenFlags;

/// Index databases that hold no usage.
const INDEX_DATABASES: &[&str] = &["conversation_summaries.db"];
/// Folders never walked: Tamma's own Antigravity sessions are kept in `antigravity-acp`, and are
/// already counted from Tamma's own turns.
const SKIPPED_DIRS: &[&str] = &["antigravity-acp"];
/// How deep below a root conversations are looked for.
const MAX_DEPTH: usize = 4;
/// Databases looked at (and cached) per scan, at most: the newest.
const MAX_FILES: usize = 5_000;
/// Databases listed per scan, at most, before the newest are picked.
const MAX_LISTED: usize = 50_000;
/// Larger databases and WAL files are skipped.
const MAX_DB_BYTES: u64 = 1 << 30;
const MAX_WAL_BYTES: u64 = 256 << 20;
/// Larger rows are skipped without being loaded.
const MAX_BLOB_BYTES: i64 = 16 << 20;
/// Fields per protobuf message; more is not a usage message.
const MAX_FIELDS: usize = 4_096;
/// Retries read per row.
const MAX_RETRIES: usize = 64;
/// Rows read per table.
const MAX_ROWS: i64 = 100_000;
/// Calls kept per database.
const MAX_CALLS: usize = 200_000;
/// A database being written waits this long, then is skipped for this scan.
const BUSY_MS: u64 = 100;
/// Databases not already cached are read for at most this long per scan.
const SCAN_BUDGET: Duration = Duration::from_secs(20);

/// One model call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityUsageRecord {
    /// Stable id (`agy`'s response id when it has one).
    pub id: String,
    /// The conversation (the database's file name).
    pub session: String,
    pub at_ms: i64,
    pub model: String,
    /// Uncached input.
    pub input: u64,
    /// Output, without thinking.
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// What a scan found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    /// Oldest first.
    pub records: Vec<AntigravityUsageRecord>,
    /// `false` when some databases were left for later (too many, out of time, or busy).
    pub complete: bool,
}

// ------------------------------------------------------------------------- protobuf

enum Wire<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

/// A decoded protobuf message: its fields in order. Fixed-width fields are skipped.
struct Msg<'a>(Vec<(u64, Wire<'a>)>);

fn varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v: u64 = 0;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*at)?;
        *at += 1;
        if shift == 63 && byte > 1 {
            return None;
        }
        v |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(v);
        }
    }
    None
}

impl<'a> Msg<'a> {
    fn decode(b: &'a [u8]) -> Option<Msg<'a>> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < b.len() {
            if out.len() >= MAX_FIELDS {
                return None;
            }
            let tag = varint(b, &mut at)?;
            let (number, wire) = (tag >> 3, tag & 7);
            if number == 0 {
                return None;
            }
            match wire {
                0 => out.push((number, Wire::Varint(varint(b, &mut at)?))),
                1 | 5 => {
                    let len = if wire == 1 { 8 } else { 4 };
                    at = at.checked_add(len).filter(|e| *e <= b.len())?;
                }
                2 => {
                    let len = usize::try_from(varint(b, &mut at)?).ok()?;
                    let end = at.checked_add(len).filter(|e| *e <= b.len())?;
                    out.push((number, Wire::Bytes(&b[at..end])));
                    at = end;
                }
                _ => return None,
            }
        }
        Some(Msg(out))
    }

    fn uint(&self, n: u64) -> u64 {
        self.0
            .iter()
            .find_map(|(k, w)| match w {
                Wire::Varint(v) if *k == n => Some(*v),
                _ => None,
            })
            .unwrap_or(0)
    }

    fn all_bytes(&self, n: u64) -> impl Iterator<Item = &'a [u8]> + '_ {
        self.0.iter().filter_map(move |(k, w)| match w {
            Wire::Bytes(b) if *k == n => Some(*b),
            _ => None,
        })
    }

    fn bytes(&self, n: u64) -> Option<&'a [u8]> {
        self.all_bytes(n).next()
    }

    fn msg(&self, n: u64) -> Option<Msg<'a>> {
        Msg::decode(self.bytes(n)?)
    }

    fn text(&self, n: u64) -> String {
        self.bytes(n)
            .and_then(|b| std::str::from_utf8(b).ok())
            .map(|s| s.trim().chars().take(128).collect())
            .unwrap_or_default()
    }

    /// A `google.protobuf.Timestamp` in milliseconds.
    fn time_ms(&self) -> Option<i64> {
        let secs = i64::try_from(self.uint(1)).ok().filter(|s| *s > 0)?;
        let nanos = i64::try_from(self.uint(2)).unwrap_or(0);
        secs.checked_mul(1000)?.checked_add(nanos / 1_000_000)
    }
}

// ------------------------------------------------------------------------- models

/// Model ids `agy` used, for records that name no model. Names `agy` records itself win.
const KNOWN_MODEL_IDS: &[(u64, &str)] = &[
    (246, "gemini-2.5-pro"),
    (312, "gemini-2.5-flash"),
    (330, "gemini-2.5-flash-lite"),
    (281, "claude-sonnet-4"),
    (290, "claude-opus-4"),
    (333, "claude-sonnet-4-5"),
    (340, "claude-haiku-4-5"),
    (1016, "gemini-3.1-pro"),
    (1018, "gemini-3-flash-preview"),
    (1026, "claude-opus-4-6"),
    (1035, "claude-sonnet-4-6"),
    (1050, "gemini-3.1-flash-lite"),
];

/// `agy`'s display name as a model id: `Gemini 3.1 Pro (High)` → `gemini-3.1-pro-high`,
/// `Claude 4.5 Sonnet` → `claude-sonnet-4-5`.
pub fn model_name(display: &str) -> String {
    let mut s = display.trim().to_ascii_lowercase();
    if let (Some(open), true) = (s.rfind('('), s.ends_with(')')) {
        let inner = s[open + 1..s.len() - 1].trim().to_owned();
        s = format!("{}-{inner}", s[..open].trim_end());
    }
    let s: String = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .replace("--", "-");
    if let Some(rest) = s.strip_prefix("claude-") {
        // `claude-4.5-sonnet` → `claude-sonnet-4-5`.
        let mut parts = rest.splitn(2, '-');
        if let (Some(ver), Some(family)) = (parts.next(), parts.next()) {
            if ver.chars().next().is_some_and(|c| c.is_ascii_digit())
                && ["sonnet", "opus", "haiku"]
                    .iter()
                    .any(|f| family.starts_with(f))
            {
                return format!("claude-{family}-{}", ver.replace('.', "-"));
            }
        }
        return s.replace('.', "-");
    }
    s
}

/// A name that names a real model (not a placeholder such as `model_placeholder_m26`).
fn concrete(model: &str) -> bool {
    let digit_after = |prefix: &str| {
        model
            .strip_prefix(prefix)
            .and_then(|r| r.chars().next())
            .is_some_and(|c| c.is_ascii_digit())
    };
    digit_after("gemini-")
        || ["claude-sonnet-", "claude-opus-", "claude-haiku-"]
            .iter()
            .any(|p| digit_after(p))
        || model.starts_with("gpt-")
}

// ------------------------------------------------------------------------- one database

/// One usage message as read from one row.
#[derive(Debug, Clone)]
struct Candidate {
    /// `agy`'s response ids.
    keys: Vec<String>,
    session: String,
    /// `<session>:<table>:<rowid>:<slot>` (slot `p`, or `r0`, `r1`, … for retries), for a call
    /// with no response id.
    fallback_id: String,
    model_id: u64,
    /// `agy`'s own name for this call's model, if it gave one.
    name: String,
    at_ms: Option<i64>,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
}

#[derive(Debug, Default)]
struct Db {
    candidates: Vec<Candidate>,
    /// Concrete names seen per model id (`None` when they disagree).
    names: HashMap<u64, Option<String>>,
}

/// What reading one database gave.
enum Read {
    Ok(Db),
    /// Not a conversation (an index, another app's file, too large, a link, malformed):
    /// remembered by fingerprint and not opened again until the file changes.
    NotConversation,
    /// A readable SQLite database with none of `agy`'s tables yet (a conversation just created):
    /// no calls. Remembered like `NotConversation` until the file changes.
    NoTables,
    /// Locked or being written: tried again on the next scan.
    Busy,
}

/// Tiers `agy` adds to a model's display name (`Gemini 3.1 Pro (High)` → `…-high`). They name a
/// setting of the same model, not another model.
const DISPLAY_TIERS: &[&str] = &[
    "-low",
    "-medium",
    "-high",
    "-max",
    "-minimal",
    "-thinking",
    "-fast",
];

/// A model name without its display tiers: `gemini-3.1-pro-high` → `gemini-3.1-pro`. Only the
/// known tiers are taken off, so `gemini-2.5-flash-lite` stays itself.
fn base_model(name: &str) -> &str {
    let mut s = name;
    while let Some(rest) = DISPLAY_TIERS
        .iter()
        .find_map(|t| s.strip_suffix(t))
        .filter(|r| !r.is_empty())
    {
        s = rest;
    }
    s
}

/// Learns the name of model `id`: its base name (without display tiers), the same whatever
/// order its tiers are seen in. Two different base names for one id leave it unnamed.
fn remember(names: &mut HashMap<u64, Option<String>>, id: u64, name: &str) {
    if id == 0 || !concrete(name) {
        return;
    }
    let base = base_model(name);
    names
        .entry(id)
        .and_modify(|seen| {
            if seen.as_deref() != Some(base) {
                *seen = None;
            }
        })
        .or_insert_with(|| Some(base.to_owned()));
}

/// Reads one row's model calls. `step`: a `steps.metadata` row, else `gen_metadata.data`.
/// `rowid` is SQLite's own id of the row, which does not move when other rows are added.
fn row_calls(blob: &[u8], step: bool, session: &str, rowid: i64, out: &mut Db) {
    let Some(root) = Msg::decode(blob) else {
        return;
    };
    let data = if step { Some(root) } else { root.msg(1) };
    let Some(data) = data else { return };
    // A step names its model only in its model message (field 24). A step without one names
    // none: its own field 12 is a conversation id, not a model.
    let empty = Msg(Vec::new());
    let step_model = if step { data.msg(24) } else { None };
    let model = match (&step_model, step) {
        (Some(m), _) => m,
        (None, true) => &empty,
        (None, false) => &data,
    };
    let (id_field, name_fields, usage_field, retry_field) = if step {
        (1, [12, 8], 9, 28)
    } else {
        (3, [19, 21], 4, 17)
    };
    let names: Vec<String> = name_fields
        .iter()
        .map(|f| model_name(&model.text(*f)))
        .collect();
    let name = names
        .iter()
        .find(|n| concrete(n))
        .or_else(|| {
            names
                .iter()
                .find(|n| !n.is_empty() && !n.starts_with("model_") && !n.starts_with("model-"))
        })
        .cloned()
        .unwrap_or_default();
    let at_ms = if step {
        data.msg(8)
            .and_then(|t| t.time_ms())
            .or_else(|| data.msg(1).and_then(|t| t.time_ms()))
    } else {
        data.msg(9).and_then(|m| m.msg(4)).and_then(|t| t.time_ms())
    };
    let primary = data.msg(usage_field);
    let entry_id = match model.uint(id_field) {
        0 => primary.as_ref().map_or(0, |u| u.uint(1)),
        id => id,
    };
    remember(&mut out.names, entry_id, &name);
    // Each usage in the row has its own slot: `p` for the call itself, `r0`, `r1`, … for its
    // retries (numbered by their place in the row, read or not).
    let retries = data
        .all_bytes(retry_field)
        .take(MAX_RETRIES)
        .enumerate()
        .filter_map(|(n, b)| Some((format!("r{n}"), Msg::decode(b)?.msg(2)?)));
    let source = if step { "step" } else { "gen" };
    for (slot, usage) in primary
        .map(|u| ("p".to_owned(), u))
        .into_iter()
        .chain(retries)
    {
        if out.candidates.len() >= MAX_CALLS {
            return;
        }
        let model_id = match usage.uint(1) {
            0 => entry_id,
            id => id,
        };
        let total_out = usage
            .uint(3)
            .max(usage.uint(9).saturating_add(usage.uint(10)));
        let reasoning = usage.uint(9).min(total_out);
        let c = Candidate {
            keys: [11, 12, 7]
                .iter()
                .map(|k| usage.text(*k))
                .filter(|k| !k.is_empty())
                .collect(),
            session: session.to_owned(),
            fallback_id: format!("{session}:{source}:{rowid}:{slot}"),
            model_id,
            name: if model_id == entry_id {
                name.clone()
            } else {
                String::new()
            },
            at_ms,
            input: usage.uint(2),
            output: total_out - reasoning,
            reasoning,
            cache_read: usage.uint(5),
            cache_write: usage.uint(4),
        };
        if [c.input, c.output, c.reasoning, c.cache_read, c.cache_write]
            .iter()
            .any(|v| *v > 0)
        {
            out.candidates.push(c);
        }
    }
}

fn read_error(e: &rusqlite::Error) -> Read {
    match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => Read::Busy,
        _ => Read::NotConversation,
    }
}

/// `path` with `suffix` appended (`x.db` → `x.db-wal`).
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The database and its WAL, shared-memory and rollback-journal files are regular files (never
/// links) of a bounded size. Any of the last three may be missing; any other error looking at one
/// refuses the database.
fn safe_files(path: &Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !m.is_file() || m.len() > MAX_DB_BYTES {
        return false;
    }
    [
        ("-wal", MAX_WAL_BYTES),
        ("-shm", MAX_WAL_BYTES),
        ("-journal", MAX_WAL_BYTES),
    ]
    .iter()
    .all(
        |(suffix, max)| match std::fs::symlink_metadata(sibling(path, suffix)) {
            Ok(m) => m.is_file() && m.len() <= *max,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        },
    )
}

fn open_read_only(path: &Path) -> rusqlite::Result<rusqlite::Connection> {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(BUSY_MS))?;
    conn.execute_batch("PRAGMA query_only = ON")?;
    Ok(conn)
}

/// Reads one conversation database. Calls timed before `since_ms` are dropped.
fn read_database(path: &Path, session: &str, since_ms: Option<i64>) -> Read {
    if !safe_files(path) {
        return Read::NotConversation;
    }
    match read_database_inner(path, session, since_ms) {
        Ok(Some(db)) => Read::Ok(db),
        Ok(None) => Read::NoTables,
        Err(e) => read_error(&e),
    }
}

/// Whether `table` has a column `column` (generated and hidden columns included).
fn has_column(conn: &rusqlite::Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_xinfo(?1) WHERE name = ?2)",
        [table, column],
        |r| r.get(0),
    )
}

fn read_database_inner(
    path: &Path,
    session: &str,
    since_ms: Option<i64>,
) -> rusqlite::Result<Option<Db>> {
    let conn = open_read_only(path)?;
    let tables: HashSet<String> = {
        let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if !tables.contains("gen_metadata") && !tables.contains("steps") {
        return Ok(None);
    }
    // One consistent view of a database that is still being written.
    conn.execute_batch("BEGIN")?;
    let mut out = Db::default();
    let read = |sql: &str, step: bool, out: &mut Db| -> rusqlite::Result<()> {
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt.query(rusqlite::params![MAX_BLOB_BYTES, MAX_ROWS])?;
        while let Some(row) = rows.next()? {
            if out.candidates.len() >= MAX_CALLS {
                break;
            }
            let rowid: i64 = row.get(0)?;
            if let rusqlite::types::ValueRef::Blob(b) = row.get_ref(1)? {
                row_calls(b, step, session, rowid, out);
            }
        }
        Ok(())
    };
    if tables.contains("gen_metadata") {
        read(
            "SELECT rowid, CASE WHEN length(data) <= ?1 THEN data END FROM gen_metadata \
             ORDER BY rowid LIMIT ?2",
            false,
            &mut out,
        )?;
    }
    // Older layouts have no `metadata` column: no step usage. Any error reading it (a damaged
    // file, an I/O error) is an error, never "no steps".
    if tables.contains("steps") && has_column(&conn, "steps", "metadata")? {
        read(
            "SELECT rowid, CASE WHEN length(metadata) <= ?1 THEN metadata END FROM steps \
             WHERE metadata IS NOT NULL ORDER BY rowid LIMIT ?2",
            true,
            &mut out,
        )?;
    }
    let conversation_ms = if tables.contains("trajectory_metadata_blob") {
        conn.query_row(
            "SELECT CASE WHEN length(data) <= ?1 THEN data END FROM trajectory_metadata_blob \
             LIMIT 1",
            [MAX_BLOB_BYTES],
            |r| r.get::<_, Option<Vec<u8>>>(0),
        )
        .ok()
        .flatten()
        .and_then(|b| Msg::decode(&b)?.msg(2)?.time_ms())
    } else {
        None
    };
    let _ = conn.execute_batch("COMMIT");
    if let Some(at) = conversation_ms {
        for c in out.candidates.iter_mut().filter(|c| c.at_ms.is_none()) {
            c.at_ms = Some(at);
        }
    }
    if let Some(since) = since_ms {
        out.candidates
            .retain(|c| c.at_ms.is_none_or(|t| t >= since));
    }
    Ok(Some(out))
}

// ------------------------------------------------------------------------- merging

/// One model call, merged from every row that recorded it.
#[derive(Debug, Clone)]
struct Merged {
    /// Response ids and row ids: how this call is recognised again.
    ids: Vec<String>,
    first_key: Option<String>,
    session: String,
    model_id: u64,
    name: String,
    at_ms: Option<i64>,
    /// The database's modified time, for a call with no time of its own.
    fallback_ms: i64,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
}

/// The same call recorded in several rows (a generation and its step, or two files) is one call:
/// the largest counts, the earliest real time and a concrete model name win.
fn merge<'c>(candidates: impl Iterator<Item = (&'c Candidate, i64)>) -> Vec<Merged> {
    let mut merged: Vec<Merged> = Vec::new();
    let mut by_key: HashMap<&'c str, usize> = HashMap::new();
    for (c, fallback_ms) in candidates {
        let found = c.keys.iter().find_map(|k| by_key.get(k.as_str()).copied());
        let i = match found {
            Some(i) => {
                let m = &mut merged[i];
                m.input = m.input.max(c.input);
                m.output = m.output.max(c.output);
                m.reasoning = m.reasoning.max(c.reasoning);
                m.cache_read = m.cache_read.max(c.cache_read);
                m.cache_write = m.cache_write.max(c.cache_write);
                if !concrete(&m.name) && (concrete(&c.name) || m.name.is_empty()) {
                    m.name = c.name.clone();
                    if c.model_id != 0 {
                        m.model_id = c.model_id;
                    }
                }
                if m.model_id == 0 {
                    m.model_id = c.model_id;
                }
                m.at_ms = match (m.at_ms, c.at_ms) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                m.ids.push(c.fallback_id.clone());
                m.ids.extend(c.keys.iter().cloned());
                i
            }
            None => {
                merged.push(Merged {
                    ids: c
                        .keys
                        .iter()
                        .cloned()
                        .chain([c.fallback_id.clone()])
                        .collect(),
                    first_key: c.keys.first().cloned(),
                    session: c.session.clone(),
                    model_id: c.model_id,
                    name: c.name.clone(),
                    at_ms: c.at_ms,
                    fallback_ms,
                    input: c.input,
                    output: c.output,
                    reasoning: c.reasoning,
                    cache_read: c.cache_read,
                    cache_write: c.cache_write,
                });
                merged.len() - 1
            }
        };
        for k in &c.keys {
            by_key.insert(k.as_str(), i);
        }
    }
    merged
}

/// The call's model: `agy`'s own concrete name, else the name learned for its id elsewhere, else
/// the known-id table (unless names for that id disagree), else whatever name it had.
fn model_for(m: &Merged, learned: &HashMap<u64, Option<String>>) -> Option<String> {
    if concrete(&m.name) {
        return Some(m.name.clone());
    }
    match learned.get(&m.model_id) {
        Some(Some(n)) => return Some(n.clone()),
        Some(None) => {}
        None => {
            if let Some((_, n)) = KNOWN_MODEL_IDS.iter().find(|(id, _)| *id == m.model_id) {
                return Some((*n).to_owned());
            }
        }
    }
    (!m.name.is_empty()).then(|| m.name.clone())
}

// ------------------------------------------------------------------------- one conversation

/// One model call in a single conversation, with its model named from that conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// How this call is recognised again: `agy`'s response ids and its row ids.
    pub ids: Vec<String>,
    /// The call's own time, when it has one.
    pub at_ms: Option<i64>,
    pub model: Option<String>,
    pub input: u64,
    /// Output, without thinking.
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// Why a conversation gave no calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unread {
    /// Not a conversation database (or not a plain file of a sensible size).
    NotConversation,
    /// Locked or being written right now.
    Busy,
}

/// The model calls in one conversation database, each once (merged as in a scan). A readable
/// SQLite database with none of `agy`'s tables yet has no calls; a file that is not a database,
/// is too large or is a link (or has one beside it) is `NotConversation`.
pub fn conversation_calls(path: &Path) -> Result<Vec<Call>, Unread> {
    let session = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let db = match read_database(path, &session, None) {
        Read::Ok(db) => db,
        Read::NoTables => return Ok(Vec::new()),
        Read::NotConversation => return Err(Unread::NotConversation),
        Read::Busy => return Err(Unread::Busy),
    };
    Ok(merge(db.candidates.iter().map(|c| (c, 0)))
        .into_iter()
        .map(|m| Call {
            model: model_for(&m, &db.names),
            ids: m.ids,
            at_ms: m.at_ms,
            input: m.input,
            output: m.output,
            reasoning: m.reasoning,
            cache_read: m.cache_read,
            cache_write: m.cache_write,
        })
        .collect())
}

// ------------------------------------------------------------------------- scanning

/// Size, modified and changed times of a file, without following a link.
type Stamp = (u64, i128, i128);
/// The database's and its WAL's stamps: new rows land in the WAL.
type Fingerprint = [Stamp; 2];

fn stamp(path: &Path) -> Stamp {
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return (0, 0, 0);
    };
    let t = |r: std::io::Result<std::time::SystemTime>| {
        r.ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i128)
    };
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec())
    };
    #[cfg(not(unix))]
    let changed = t(m.created());
    (m.len(), t(m.modified()), changed)
}

fn fingerprint(path: &Path) -> Fingerprint {
    [stamp(path), stamp(&sibling(path, "-wal"))]
}

fn modified_ms(path: &Path) -> i64 {
    stamp(path).1.div_euclid(1_000_000).try_into().unwrap_or(0)
}

/// A real folder: exists and is not a link.
fn real_dir(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

/// The folders `agy` keeps conversations in for this user: `~/.gemini/antigravity`,
/// `antigravity-cli`, `antigravity-ide`, `antigravity-backup` and `~/.config/antigravity`
/// (each one's `conversations` folder when it has one). `home` must be absolute, and no folder
/// from `home` down may be a link; a root that fails either check is left out.
pub fn history_roots(home: &Path) -> Vec<PathBuf> {
    if !home.is_absolute() {
        return Vec::new();
    }
    let candidates = [
        (".gemini", "antigravity"),
        (".gemini", "antigravity-cli"),
        (".gemini", "antigravity-ide"),
        (".gemini", "antigravity-backup"),
        (".config", "antigravity"),
    ];
    let mut roots = Vec::new();
    for (parent, name) in candidates {
        let parent = home.join(parent);
        let root = parent.join(name);
        if !real_dir(&parent) || !real_dir(&root) {
            continue;
        }
        let nested = root.join("conversations");
        match std::fs::symlink_metadata(&nested) {
            Ok(m) if m.is_dir() => roots.push(nested),
            // A `conversations` link (or file) is refused, not walked around.
            Ok(_) => {}
            Err(_) => roots.push(root),
        }
    }
    roots
}

fn excluded(path: &Path, exclude: &[PathBuf]) -> bool {
    exclude.iter().any(|e| path.starts_with(e))
}

/// The newest modified time of a database and its WAL (new rows land in the WAL first).
fn newest_ms(path: &Path) -> i64 {
    modified_ms(path).max(modified_ms(&sibling(path, "-wal")))
}

/// Lists the conversation databases below `dir` changed at or after `since_ms`, with that time.
/// `false` when the listing stopped early at [`MAX_LISTED`].
fn walk(
    dir: &Path,
    depth: usize,
    exclude: &[PathBuf],
    since_ms: i64,
    out: &mut Vec<(PathBuf, i64)>,
) -> bool {
    if depth > MAX_DEPTH {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        // `DirEntry::file_type` does not follow links: a link is neither a file nor a folder.
        let Ok(ft) = e.file_type() else { continue };
        let path = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        if excluded(&path, exclude) {
            continue;
        }
        if ft.is_dir() {
            if !SKIPPED_DIRS.contains(&name.as_ref())
                && !walk(&path, depth + 1, exclude, since_ms, out)
            {
                return false;
            }
        } else if ft.is_file() && name.ends_with(".db") && !INDEX_DATABASES.contains(&name.as_ref())
        {
            // Not written to since the window opened: it holds no call inside it.
            let newest = newest_ms(&path);
            if newest < since_ms {
                continue;
            }
            if out.len() >= MAX_LISTED {
                return false;
            }
            out.push((path, newest));
        }
    }
    true
}

#[derive(Debug)]
struct Entry {
    print: Fingerprint,
    /// Calls before this were dropped when the file was read.
    since_ms: i64,
    /// `None`: not a conversation.
    db: Option<Arc<Db>>,
}

/// Reads `agy`'s conversation databases, re-reading only those that changed since the last scan.
/// Shareable: scans run one at a time (a second one waits, then finds the first one's work in
/// the cache rather than reading the same files alongside it), and the cache is locked only to
/// look up or store an entry, never while a database is being read.
#[derive(Debug)]
pub struct AntigravityUsageReader {
    /// Held for a whole scan.
    scanning: Mutex<()>,
    cache: Mutex<HashMap<PathBuf, Entry>>,
    /// Databases actually opened, over the reader's life.
    reads: AtomicUsize,
    /// [`MAX_FILES`] and [`SCAN_BUDGET`] (smaller in tests).
    max_files: usize,
    budget: Duration,
}

impl Default for AntigravityUsageReader {
    fn default() -> Self {
        Self {
            scanning: Mutex::default(),
            cache: Mutex::default(),
            reads: AtomicUsize::new(0),
            max_files: MAX_FILES,
            budget: SCAN_BUDGET,
        }
    }
}

impl AntigravityUsageReader {
    pub fn new() -> Self {
        Self::default()
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Entry>> {
        self.cache.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Every model call at or after `since_ms` in the databases below `roots`, oldest first.
    /// Nothing at or below a folder in `exclude` is read. Databases not written to since
    /// `since_ms` are not opened; the others are read newest first, so when there are more than
    /// [`MAX_FILES`] or the time budget runs out it is the oldest that wait (and the scan says it
    /// is not complete; asking again carries on, as finished databases are cached).
    pub fn scan(&self, roots: &[PathBuf], exclude: &[PathBuf], since_ms: i64) -> Scan {
        let _one_at_a_time = self.scanning.lock().unwrap_or_else(|p| p.into_inner());
        let started = Instant::now();
        let mut files = Vec::new();
        let mut complete = true;
        for root in roots {
            if real_dir(root) && !excluded(root, exclude) {
                complete &= walk(root, 0, exclude, since_ms, &mut files);
            }
        }
        files.sort_by(|(pa, a), (pb, b)| b.cmp(a).then_with(|| pa.cmp(pb)));
        if files.len() > self.max_files {
            files.truncate(self.max_files);
            complete = false;
        }
        // The cache keeps only the databases this scan wants, so it never fills up with files
        // that were removed, have aged out of the window, or were pushed out by newer ones.
        {
            let wanted: HashSet<&Path> = files.iter().map(|(p, _)| p.as_path()).collect();
            self.cache().retain(|k, _| wanted.contains(k.as_path()));
        }
        let mut dbs: Vec<(Arc<Db>, i64)> = Vec::new();
        for (path, newest) in files {
            let print = fingerprint(&path);
            let hit = self
                .cache()
                .get(&path)
                .filter(|e| e.print == print && e.since_ms <= since_ms)
                .map(|e| e.db.clone());
            let db = match hit {
                Some(db) => db,
                None => {
                    if started.elapsed() > self.budget {
                        complete = false;
                        continue;
                    }
                    self.reads.fetch_add(1, Ordering::Relaxed);
                    let session = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    let db = match read_database(&path, &session, Some(since_ms)) {
                        Read::Ok(db) => Some(Arc::new(db)),
                        Read::NotConversation | Read::NoTables => None,
                        Read::Busy => {
                            complete = false;
                            continue;
                        }
                    };
                    // At most `max_files` entries: only this scan's files are kept.
                    self.cache().insert(
                        path.clone(),
                        Entry {
                            print,
                            since_ms,
                            db: db.clone(),
                        },
                    );
                    db
                }
            };
            if let Some(db) = db {
                dbs.push((db, newest));
            }
        }
        Scan {
            records: resolve(&dbs, since_ms),
            complete,
        }
    }
}

/// Names each call's model, merges calls seen more than once, and keeps those since `since_ms`.
fn resolve(dbs: &[(Arc<Db>, i64)], since_ms: i64) -> Vec<AntigravityUsageRecord> {
    let mut learned: HashMap<u64, Option<String>> = HashMap::new();
    for (db, _) in dbs {
        for (id, name) in &db.names {
            match name {
                Some(n) => remember(&mut learned, *id, n),
                None => {
                    learned.insert(*id, None);
                }
            }
        }
    }
    let all = dbs
        .iter()
        .flat_map(|(db, at)| db.candidates.iter().map(move |c| (c, *at)));
    let mut out: Vec<AntigravityUsageRecord> = merge(all)
        .into_iter()
        .map(|m| AntigravityUsageRecord {
            model: model_for(&m, &learned).unwrap_or_else(|| {
                if m.model_id > 0 {
                    format!("antigravity-model-{}", m.model_id)
                } else {
                    "antigravity-unknown".to_owned()
                }
            }),
            id: m.first_key.as_ref().map_or_else(
                || m.ids.last().cloned().unwrap_or_default(),
                |k| format!("agy:{k}"),
            ),
            at_ms: m.at_ms.unwrap_or(m.fallback_ms),
            session: m.session,
            input: m.input,
            output: m.output,
            reasoning: m.reasoning,
            cache_read: m.cache_read,
            cache_write: m.cache_write,
        })
        .filter(|r| r.at_ms >= since_ms)
        .collect();
    out.sort_by(|a, b| a.at_ms.cmp(&b.at_ms).then_with(|| a.id.cmp(&b.id)));
    out
}

#[cfg(any(test, feature = "test-fixtures"))]
pub mod fixture {
    //! Small protobuf encoders for building test databases (no real user data).

    pub fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push((v as u8) | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    #[derive(Debug, Default, Clone)]
    pub struct Enc(pub Vec<u8>);

    impl Enc {
        pub fn uint(mut self, field: u64, v: u64) -> Self {
            varint(field << 3, &mut self.0);
            varint(v, &mut self.0);
            self
        }
        pub fn bytes(mut self, field: u64, b: &[u8]) -> Self {
            varint((field << 3) | 2, &mut self.0);
            varint(b.len() as u64, &mut self.0);
            self.0.extend_from_slice(b);
            self
        }
        pub fn text(self, field: u64, s: &str) -> Self {
            self.bytes(field, s.as_bytes())
        }
        pub fn msg(self, field: u64, m: Enc) -> Self {
            self.bytes(field, &m.0)
        }
    }

    pub fn time(ms: i64) -> Enc {
        Enc::default()
            .uint(1, (ms / 1000) as u64)
            .uint(2, ((ms % 1000) * 1_000_000) as u64)
    }

    /// A usage message: input, output, cache reads, thinking, response id.
    pub fn usage(
        model_id: u64,
        input: u64,
        output: u64,
        cached: u64,
        thinking: u64,
        key: &str,
    ) -> Enc {
        let mut u = Enc::default()
            .uint(1, model_id)
            .uint(2, input)
            .uint(3, output)
            .uint(5, cached)
            .uint(9, thinking);
        if !key.is_empty() {
            u = u.text(11, key);
        }
        u
    }

    /// A `gen_metadata.data` blob.
    pub fn generation(model_id: u64, name: &str, at_ms: i64, usage: Enc) -> Vec<u8> {
        let mut data = Enc::default()
            .uint(3, model_id)
            .msg(4, usage)
            .msg(9, Enc::default().msg(4, time(at_ms)));
        if !name.is_empty() {
            data = data.text(19, name);
        }
        Enc::default().msg(1, data).0
    }

    /// A `steps.metadata` blob.
    pub fn step(model_id: u64, name: &str, at_ms: i64, usage: Enc) -> Vec<u8> {
        let mut model = Enc::default().uint(1, model_id);
        if !name.is_empty() {
            model = model.text(12, name);
        }
        Enc::default()
            .msg(24, model)
            .msg(9, usage)
            .msg(8, time(at_ms))
            .0
    }

    pub const SCHEMA: &str = "
        CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);
        CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER,
                            step_payload BLOB, metadata BLOB);
        CREATE TABLE trajectory_metadata_blob (id INTEGER PRIMARY KEY, data BLOB);";
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    const T: i64 = 1_800_000_000_000;

    fn db(path: &Path) -> rusqlite::Connection {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let c = rusqlite::Connection::open(path).unwrap();
        c.execute_batch(SCHEMA).unwrap();
        c
    }

    fn put(c: &rusqlite::Connection, table: &str, col: &str, idx: i64, blob: &[u8]) {
        c.execute(
            &format!("INSERT INTO {table} (idx, {col}) VALUES (?1, ?2)"),
            rusqlite::params![idx, blob],
        )
        .unwrap();
    }

    fn one(root: &Path) -> Vec<PathBuf> {
        vec![root.to_path_buf()]
    }

    /// Sets a file's modified time.
    fn touch(path: &Path, ms: i64) {
        let at = std::time::UNIX_EPOCH + Duration::from_millis(ms as u64);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test]
    fn model_names() {
        assert_eq!(model_name("Gemini 3.1 Pro (High)"), "gemini-3.1-pro-high");
        assert_eq!(model_name("Claude 4.5 Sonnet"), "claude-sonnet-4-5");
        assert_eq!(model_name("claude-opus-4.6"), "claude-opus-4-6");
        assert_eq!(model_name("  "), "");
        assert!(concrete("gemini-3-flash-preview"));
        assert!(!concrete("model_placeholder_m26"));
    }

    #[test]
    fn output_and_thinking_fields() {
        // Field 10 is output beyond field 3; field 9 is thinking.
        let mut u = usage(1016, 1, 4, 0, 3, "k").0;
        fixture::varint(10 << 3, &mut u);
        fixture::varint(5, &mut u);
        let mut out = Db::default();
        row_calls(&step(1016, "", T, Enc(u)), true, "s", 0, &mut out);
        let c = &out.candidates[0];
        assert_eq!((c.output, c.reasoning), (5, 3), "output 8 = 3 thinking + 5");
    }

    #[test]
    fn oversized_messages_are_refused() {
        let mut many = Enc::default();
        for _ in 0..=MAX_FIELDS {
            many = many.uint(1, 1);
        }
        assert!(Msg::decode(&many.0).is_none());
        assert!(
            Msg::decode(&[0x0a, 0xff, 0xff, 0xff, 0x0f]).is_none(),
            "length past the end"
        );
    }

    #[test]
    fn reads_both_tables_counts_each_call_once_and_names_models() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("conversations");
        let c = db(&root.join("conv-a.db"));
        // The same call in both tables: the generation row knows less (no name, smaller counts,
        // a later time). The merged call keeps the most of each.
        put(
            &c,
            "gen_metadata",
            "data",
            1,
            &generation(1016, "", T + 1_500, usage(1016, 90, 40, 0, 10, "r-1")),
        );
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(
                1016,
                "Gemini 3.1 Pro",
                T + 1_000,
                usage(1016, 100, 40, 500, 10, "r-1"),
            ),
        );
        // Another call whose model id appears without a name: named from the learned id.
        put(
            &c,
            "steps",
            "metadata",
            2,
            &step(1016, "", T + 2_000, usage(0, 7, 3, 0, 0, "r-2")),
        );
        // An id never named anywhere and not in the table.
        put(
            &c,
            "steps",
            "metadata",
            3,
            &step(9_999, "", T + 3_000, usage(9_999, 1, 1, 0, 0, "r-3")),
        );
        // A placeholder name falls back to the known table.
        put(
            &c,
            "steps",
            "metadata",
            4,
            &step(
                312,
                "model_placeholder_m9",
                T + 4_000,
                usage(312, 2, 2, 0, 0, "r-4"),
            ),
        );
        // Before the window.
        put(
            &c,
            "steps",
            "metadata",
            5,
            &step(312, "", T - 10_000, usage(312, 5, 5, 0, 0, "r-0")),
        );
        // A row that is not protobuf at all is skipped quietly.
        put(&c, "steps", "metadata", 6, &[0xff, 0xff, 0xff]);
        drop(c);
        // Written after the window opened (the window is in the future here).
        touch(&root.join("conv-a.db"), T + 60_000);

        let got = AntigravityUsageReader::new()
            .scan(&one(&root), &[], T)
            .records;
        let models: Vec<&str> = got.iter().map(|r| r.model.as_str()).collect();
        assert_eq!(
            models,
            [
                "gemini-3.1-pro",
                "gemini-3.1-pro",
                "antigravity-model-9999",
                "gemini-2.5-flash"
            ]
        );
        let first = &got[0];
        assert_eq!(first.id, "agy:r-1");
        assert_eq!(first.session, "conv-a");
        assert_eq!(first.at_ms, T + 1_000);
        assert_eq!(
            (first.input, first.output, first.reasoning, first.cache_read),
            (100, 30, 10, 500)
        );
    }

    #[test]
    fn a_step_without_a_model_message_never_takes_its_conversation_id_as_the_model() {
        let dir = tempfile::tempdir().unwrap();
        // As real `agy` steps look: no field 24, the conversation id in field 12.
        let bare = |key: &str| {
            Enc::default()
                .text(12, "a164420e-90cd-4598-be1f-8c2efcc44550")
                .msg(9, usage(1532, 10, 5, 100, 1, key))
                .msg(8, time(T))
                .0
        };
        // Alone, the call keeps its model id but gets no made-up name.
        let alone = dir.path().join("alone.db");
        put(&db(&alone), "steps", "metadata", 1, &bare("r-alone"));
        let calls = conversation_calls(&alone).unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].model, None);
        // Next to a generation that names model 1532, the scan names it from there.
        let named = dir.path().join("named.db");
        let c = db(&named);
        put(&c, "steps", "metadata", 1, &bare("r-step"));
        put(
            &c,
            "gen_metadata",
            "data",
            1,
            &generation(
                1532,
                "gemini-4-neon",
                T + 1_000,
                usage(1532, 3, 2, 0, 0, "r-gen"),
            ),
        );
        drop(c);
        let scanned = AntigravityUsageReader::new()
            .scan(&one(dir.path()), &[], 0)
            .records;
        assert_eq!(scanned.len(), 3);
        assert!(
            scanned.iter().all(|r| r.model == "gemini-4-neon"),
            "{scanned:?}"
        );
    }

    #[test]
    fn display_tiers_keep_the_base_name_in_any_order_and_other_models_disagree() {
        let tiered = ["gemini-4-neon-high", "gemini-4-neon-low", "gemini-4-neon"];
        let orders = [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        for order in orders {
            let mut names = HashMap::new();
            for i in order {
                remember(&mut names, 1532, tiered[i]);
            }
            assert_eq!(
                names.get(&1532),
                Some(&Some("gemini-4-neon".to_owned())),
                "{order:?}"
            );
        }
        // Only the tier seen, never the base: still the base name.
        let mut names = HashMap::new();
        remember(&mut names, 1, "gemini-3.1-pro-thinking");
        remember(&mut names, 1, "gemini-3.1-pro-max");
        assert_eq!(names.get(&1), Some(&Some("gemini-3.1-pro".to_owned())));
        // Different models: a version or a variant is not a tier.
        for (a, b) in [
            ("claude-sonnet-4", "claude-sonnet-4-5"),
            ("gemini-2.5-flash", "gemini-2.5-flash-lite"),
            ("gemini-4-neon", "gemini-4-hydrogen"),
        ] {
            for (x, y) in [(a, b), (b, a)] {
                let mut names = HashMap::new();
                remember(&mut names, 7, x);
                remember(&mut names, 7, y);
                assert_eq!(names.get(&7), Some(&None), "{x} vs {y}");
                // Once they disagree, a third name does not bring one back.
                remember(&mut names, 7, x);
                assert_eq!(names.get(&7), Some(&None));
            }
        }
        assert_eq!(base_model("gemini-2.5-flash-lite"), "gemini-2.5-flash-lite");
        assert_eq!(base_model("-high"), "-high");
    }

    #[test]
    fn calls_without_a_response_id_keep_their_row_ids_as_rows_are_added() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.db");
        let c = db(&path);
        // A step with no usage yet sits before the one with calls.
        c.execute("INSERT INTO steps (idx, metadata) VALUES (1, NULL)", [])
            .unwrap();
        let retry = |input| Enc::default().msg(2, usage(1016, input, 1, 0, 0, "")).0;
        let row = Enc(step(1016, "", T, usage(1016, 1, 1, 0, 0, "")))
            .bytes(28, &retry(2))
            .bytes(28, &retry(3));
        put(&c, "steps", "metadata", 2, &row.0);
        let ids = |path: &Path| -> Vec<Vec<String>> {
            conversation_calls(path)
                .unwrap()
                .into_iter()
                .map(|c| c.ids)
                .collect()
        };
        let want = vec![
            vec!["s:step:2:p".to_owned()],
            vec!["s:step:2:r0".to_owned()],
            vec!["s:step:2:r1".to_owned()],
        ];
        assert_eq!(ids(&path), want);
        // The earlier step gets its usage later: the ids already seen do not move.
        c.execute(
            "UPDATE steps SET metadata = ?1 WHERE idx = 1",
            [step(1016, "", T, usage(1016, 9, 9, 0, 0, ""))],
        )
        .unwrap();
        let got = ids(&path);
        assert_eq!(got[0], vec!["s:step:1:p".to_owned()]);
        assert_eq!(got[1..], want[..]);
    }

    #[test]
    fn a_new_database_without_tables_has_no_calls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.db");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA user_version = 1;")
            .unwrap();
        assert_eq!(conversation_calls(&path), Ok(Vec::new()));
        std::fs::write(dir.path().join("junk.db"), b"not a database").unwrap();
        assert_eq!(
            conversation_calls(&dir.path().join("junk.db")),
            Err(Unread::NotConversation)
        );
    }

    #[test]
    fn a_rollback_journal_that_is_a_link_or_too_large_refuses_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("j.db");
        put(
            &db(&path),
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "j-1")),
        );
        assert_eq!(conversation_calls(&path).unwrap().len(), 1);
        let journal = sibling(&path, "-journal");
        std::fs::File::create(&journal)
            .unwrap()
            .set_len(MAX_WAL_BYTES + 1)
            .unwrap();
        assert_eq!(conversation_calls(&path), Err(Unread::NotConversation));
        std::fs::remove_file(&journal).unwrap();
        #[cfg(unix)]
        {
            let elsewhere = dir.path().join("elsewhere");
            std::fs::write(&elsewhere, b"").unwrap();
            std::os::unix::fs::symlink(&elsewhere, &journal).unwrap();
            assert_eq!(conversation_calls(&path), Err(Unread::NotConversation));
        }
    }

    #[test]
    fn old_databases_are_not_opened_and_the_newest_are_read_first() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("conversations");
        for (name, written) in [("old", T - 1), ("newer", T + 10), ("newest", T + 20)] {
            let path = root.join(format!("{name}.db"));
            put(
                &db(&path),
                "steps",
                "metadata",
                1,
                &step(1016, "", T + 1, usage(1016, 1, 1, 0, 0, name)),
            );
            touch(&path, written);
        }
        // Not changed since the window opened: never opened at all.
        let reader = AntigravityUsageReader::new();
        let got = reader.scan(&one(&root), &[], T);
        assert!(got.complete);
        let ids: Vec<&str> = got.records.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["agy:newer", "agy:newest"]);
        assert_eq!(reader.reads.load(Ordering::Relaxed), 2);

        // Room for one database only: the newest is read, and the scan says it is incomplete.
        let reader = AntigravityUsageReader {
            max_files: 1,
            ..AntigravityUsageReader::new()
        };
        let got = reader.scan(&one(&root), &[], T);
        assert!(!got.complete);
        let ids: Vec<&str> = got.records.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["agy:newest"]);

        // Out of time: nothing new is opened, and the scan says so.
        let reader = AntigravityUsageReader {
            budget: Duration::ZERO,
            ..AntigravityUsageReader::new()
        };
        let got = reader.scan(&one(&root), &[], T);
        assert!(!got.complete);
        assert!(got.records.is_empty());
        assert_eq!(reader.reads.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn one_conversation_merges_like_a_scan() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("s-1.db");
        let c = db(&path);
        // The generation row comes first and knows less; it must not hide the step row.
        put(
            &c,
            "gen_metadata",
            "data",
            1,
            &generation(1016, "", T + 5, usage(1016, 1, 4, 0, 1, "r")),
        );
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "Gemini 3.1 Pro", T, usage(1016, 10, 4, 20, 1, "r")),
        );
        put(
            &c,
            "steps",
            "metadata",
            2,
            &step(4_242, "", T, usage(4_242, 1, 1, 0, 0, "")),
        );
        let calls = conversation_calls(&path).unwrap();
        assert_eq!(calls.len(), 2);
        let first = &calls[0];
        assert_eq!(first.model.as_deref(), Some("gemini-3.1-pro"));
        assert_eq!(
            (first.input, first.output, first.reasoning, first.cache_read),
            (10, 3, 1, 20)
        );
        assert_eq!(first.at_ms, Some(T));
        assert!(first.ids.contains(&"r".to_owned()));
        assert_eq!(calls[1].model, None, "an unknown id names no model");
        assert_eq!(calls[1].ids, vec!["s-1:step:2:p".to_owned()]);
        assert_eq!(
            conversation_calls(&home.path().join("missing.db")),
            Err(Unread::NotConversation)
        );
    }

    #[test]
    fn a_full_cache_still_takes_new_databases_and_drops_the_ones_left_behind() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("conversations");
        for (name, written) in [("a", T + 10), ("b", T + 20), ("c", T + 30)] {
            let path = root.join(format!("{name}.db"));
            put(
                &db(&path),
                "steps",
                "metadata",
                1,
                &step(1016, "", T + 1, usage(1016, 1, 1, 0, 0, name)),
            );
            touch(&path, written);
        }
        let reader = AntigravityUsageReader {
            max_files: 2,
            ..AntigravityUsageReader::new()
        };
        assert!(!reader.scan(&one(&root), &[], T).complete);
        assert_eq!(reader.reads.load(Ordering::Relaxed), 2);
        // `a` is written again and is now among the newest two: it is read and cached in place
        // of `b`, so the next scans read nothing.
        touch(&root.join("a.db"), T + 40);
        let ids = |scan: Scan| -> Vec<String> { scan.records.into_iter().map(|r| r.id).collect() };
        assert_eq!(ids(reader.scan(&one(&root), &[], T)), ["agy:a", "agy:c"]);
        assert_eq!(reader.reads.load(Ordering::Relaxed), 3);
        assert_eq!(ids(reader.scan(&one(&root), &[], T)), ["agy:a", "agy:c"]);
        assert_eq!(reader.reads.load(Ordering::Relaxed), 3);
        let mut cached: Vec<PathBuf> = reader.cache().keys().cloned().collect();
        cached.sort();
        assert_eq!(cached, [root.join("a.db"), root.join("c.db")]);
    }

    #[test]
    fn a_damaged_steps_table_is_an_error_but_a_missing_column_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let gen = generation(1016, "", T, usage(1016, 1, 1, 0, 0, "g-1"));
        // An older layout: `steps` without a `metadata` column. The generations still count.
        let older = dir.path().join("older.db");
        let c = rusqlite::Connection::open(&older).unwrap();
        c.execute_batch(
            "CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);
             CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER);
             INSERT INTO steps (idx, step_type) VALUES (1, 1);",
        )
        .unwrap();
        put(&c, "gen_metadata", "data", 1, &gen);
        drop(c);
        assert_eq!(conversation_calls(&older).unwrap().len(), 1);
        // The `steps` table's page is damaged: reading it fails, which is not "no steps".
        let damaged = dir.path().join("damaged.db");
        let c = db(&damaged);
        put(&c, "gen_metadata", "data", 1, &gen);
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "s-1")),
        );
        let (root_page, page_size): (u64, u64) = (
            c.query_row(
                "SELECT rootpage FROM sqlite_master WHERE name = 'steps'",
                [],
                |r| r.get(0),
            )
            .unwrap(),
            c.query_row("PRAGMA page_size", [], |r| r.get(0)).unwrap(),
        );
        drop(c);
        assert_eq!(conversation_calls(&damaged).unwrap().len(), 2);
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::File::options().write(true).open(&damaged).unwrap();
            f.seek(SeekFrom::Start((root_page - 1) * page_size))
                .unwrap();
            f.write_all(&vec![0xff; page_size as usize]).unwrap();
        }
        assert_eq!(conversation_calls(&damaged), Err(Unread::NotConversation));
    }

    #[test]
    fn scans_at_the_same_time_read_each_database_once() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("conversations");
        for n in 0..8 {
            put(
                &db(&root.join(format!("c{n}.db"))),
                "steps",
                "metadata",
                1,
                &step(1016, "", T, usage(1016, 1, 1, 0, 0, &format!("k{n}"))),
            );
        }
        let reader = AntigravityUsageReader::new();
        let roots = one(&root);
        std::thread::scope(|s| {
            let scans: Vec<_> = (0..4)
                .map(|_| s.spawn(|| reader.scan(&roots, &[], 0)))
                .collect();
            for scan in scans {
                let scan = scan.join().unwrap();
                assert!(scan.complete);
                assert_eq!(scan.records.len(), 8);
            }
        });
        assert_eq!(reader.reads.load(Ordering::Relaxed), 8);
    }

    #[test]
    fn index_and_foreign_databases_are_skipped_and_not_reopened() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("antigravity-cli");
        std::fs::create_dir_all(&root).unwrap();
        let c = rusqlite::Connection::open(root.join("conversation_summaries.db")).unwrap();
        c.execute_batch("CREATE TABLE steps (idx INTEGER, metadata BLOB);")
            .unwrap();
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "Gemini 3.1 Pro", T, usage(1016, 9, 9, 0, 0, "x")),
        );
        let other = rusqlite::Connection::open(root.join("settings.db")).unwrap();
        other
            .execute_batch("CREATE TABLE kv (k TEXT, v TEXT);")
            .unwrap();
        std::fs::write(root.join("broken.db"), b"not a database").unwrap();
        let reader = AntigravityUsageReader::new();
        assert!(reader.scan(&one(&root), &[], 0).records.is_empty());
        // The index is never opened; the other two are opened once and remembered.
        assert_eq!(reader.reads.load(Ordering::Relaxed), 2);
        assert!(reader.scan(&one(&root), &[], 0).records.is_empty());
        assert_eq!(reader.reads.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_wal_database_being_written_and_a_locked_one_fail_quietly() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("conversations");
        let c = db(&root.join("live.db"));
        c.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "Gemini 3.1 Pro", T, usage(1016, 5, 5, 0, 0, "w-1")),
        );
        let reader = AntigravityUsageReader::new();
        // Rows still only in the WAL are read while the writer stays open.
        assert_eq!(reader.scan(&one(&root), &[], 0).records.len(), 1);
        // A new row changes the WAL's fingerprint, so the rescan sees it.
        put(
            &c,
            "steps",
            "metadata",
            2,
            &step(
                1016,
                "Gemini 3.1 Pro",
                T + 1,
                usage(1016, 5, 5, 0, 0, "w-2"),
            ),
        );
        assert_eq!(reader.scan(&one(&root), &[], 0).records.len(), 2);

        // Locked exclusively by its writer: skipped for now, without an error or a stall.
        let locked = db(&root.join("locked.db"));
        put(
            &locked,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "l-1")),
        );
        locked
            .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
            .unwrap();
        let started = Instant::now();
        let got = reader.scan(&one(&root), &[], 0);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(got.records.len(), 2);
        assert!(
            !got.complete,
            "a database left for later makes the scan incomplete"
        );
        locked.execute_batch("COMMIT;").unwrap();
        drop(locked);
        let got = reader.scan(&one(&root), &[], 0);
        assert_eq!(got.records.len(), 3, "read once it is free");
        assert!(got.complete);
    }

    #[test]
    fn unchanged_databases_are_not_read_again_and_removed_ones_leave_the_cache() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("conversations");
        let c = db(&root.join("a.db"));
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "a-1")),
        );
        drop(c);
        let reader = AntigravityUsageReader::new();
        assert_eq!(reader.scan(&one(&root), &[], 0).records.len(), 1);
        assert_eq!(reader.scan(&one(&root), &[], 0).records.len(), 1);
        assert_eq!(reader.reads.load(Ordering::Relaxed), 1);
        // An earlier window than the cached read needs a fresh read.
        assert_eq!(reader.scan(&one(&root), &[], -1).records.len(), 1);
        assert_eq!(reader.reads.load(Ordering::Relaxed), 2);
        std::fs::remove_file(root.join("a.db")).unwrap();
        assert!(reader.scan(&one(&root), &[], 0).records.is_empty());
        assert!(reader.cache().is_empty());
    }

    #[test]
    fn tammas_own_sessions_and_excluded_folders_are_never_read() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("antigravity");
        let mine = db(&root.join("antigravity-acp/conversations/s.db"));
        put(
            &mine,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "tamma")),
        );
        let other = db(&root.join("profiles/p/conversations/o.db"));
        put(
            &other,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "excluded")),
        );
        let kept = db(&root.join("conversations/k.db"));
        put(
            &kept,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "kept")),
        );
        let reader = AntigravityUsageReader::new();
        let got = reader
            .scan(&one(&root), &[root.join("profiles")], 0)
            .records;
        let ids: Vec<&str> = got.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["agy:kept"]);
        assert!(reader
            .scan(&one(&root), std::slice::from_ref(&root), 0)
            .records
            .is_empty());
    }

    #[test]
    fn history_roots_are_the_usual_folders_only() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".gemini/antigravity/conversations")).unwrap();
        std::fs::create_dir_all(home.path().join(".gemini/antigravity-cli")).unwrap();
        std::fs::create_dir_all(home.path().join(".config/antigravity")).unwrap();
        assert_eq!(
            history_roots(home.path()),
            vec![
                home.path().join(".gemini/antigravity/conversations"),
                home.path().join(".gemini/antigravity-cli"),
                home.path().join(".config/antigravity"),
            ]
        );
        assert!(history_roots(Path::new("relative/home")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed_anywhere() {
        use std::os::unix::fs::symlink;
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join("real");
        let c = db(&target.join("conversations/x.db"));
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "x-1")),
        );
        drop(c);

        // `~/.gemini` itself is a link.
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(elsewhere.path().join("gem/antigravity/conversations")).unwrap();
        symlink(elsewhere.path().join("gem"), home.path().join(".gemini")).unwrap();
        assert!(history_roots(home.path()).is_empty());

        // `~/.gemini/antigravity` is a link.
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".gemini")).unwrap();
        symlink(&target, home.path().join(".gemini/antigravity")).unwrap();
        assert!(history_roots(home.path()).is_empty());

        // `conversations` is a link: the root is refused, not walked around.
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".gemini/antigravity")).unwrap();
        symlink(
            target.join("conversations"),
            home.path().join(".gemini/antigravity/conversations"),
        )
        .unwrap();
        assert!(history_roots(home.path()).is_empty());

        // Links inside a root: to a database, to a folder, and a database whose WAL is a link.
        let root = home.path().join("plain");
        std::fs::create_dir_all(&root).unwrap();
        symlink(target.join("conversations/x.db"), root.join("x.db")).unwrap();
        symlink(target.join("conversations"), root.join("more")).unwrap();
        let w = db(&root.join("w.db"));
        put(
            &w,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "w-1")),
        );
        drop(w);
        std::fs::write(elsewhere.path().join("w.db-wal"), b"").unwrap();
        symlink(elsewhere.path().join("w.db-wal"), root.join("w.db-wal")).unwrap();
        assert!(AntigravityUsageReader::new()
            .scan(&one(&root), &[], 0)
            .records
            .is_empty());
        assert_eq!(
            conversation_calls(&root.join("x.db")),
            Err(Unread::NotConversation)
        );
        assert_eq!(
            conversation_calls(&root.join("w.db")),
            Err(Unread::NotConversation)
        );
        // A root that is itself a link is not scanned.
        assert!(AntigravityUsageReader::new()
            .scan(&one(&root.join("more")), &[], 0)
            .records
            .is_empty());
    }

    #[test]
    fn a_row_larger_than_the_cap_is_skipped_without_loading_it() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("conversations");
        let c = db(&root.join("big.db"));
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "ok")),
        );
        c.execute(
            "INSERT INTO steps (idx, metadata) VALUES (2, zeroblob(?1))",
            [MAX_BLOB_BYTES + 1],
        )
        .unwrap();
        drop(c);
        assert_eq!(
            AntigravityUsageReader::new()
                .scan(&one(&root), &[], 0)
                .records
                .len(),
            1
        );
    }
}
