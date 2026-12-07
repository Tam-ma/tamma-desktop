//! Token usage of one Antigravity (`agy`) conversation, read from its database on this computer.
//!
//! `agy` reports no token counts over ACP. It does keep them: every conversation is a SQLite file
//! whose rows hold protobuf messages with the model and the input, output, cache and thinking token
//! counts of each model call. Tamma reads only the conversation databases of its own sessions (in
//! the profile it gives `agy`), to fill in the usage of its own Antigravity turns:
//!
//! * `gen_metadata.data` — field 1 is the generation: usage in field 4, retries in field 17
//!   (each with its usage in field 2), model id in field 3 and model names in fields 19 and 21;
//! * `steps.metadata` — usage in field 9, retries in field 28, and model in field 24 (id in 1,
//!   names in 12 and 8).
//!
//! A usage message holds the model id (1), uncached input (2), output (3), cache writes (4),
//! cache reads (5), thinking (9), more output (10) and the response ids (11, 12, 7) that let the
//! same call seen in both tables count once. Output is the larger of field 3 and fields 9 + 10;
//! thinking is field 9 (never more than the output).
//!
//! **This is `agy`'s private on-disk format.** A database that is locked, too large, a link, in
//! another shape or simply not a conversation gives no calls, and the caller is told which: it
//! never guesses. Files are opened read-only (`query_only`), no link is followed (not the
//! database and not its WAL, shared-memory or journal file), every read is bounded, and nothing
//! read here leaves this computer.
#![cfg_attr(test, allow(clippy::disallowed_types))]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::OpenFlags;
use sha2::{Digest, Sha256};

/// Larger databases, and larger WAL, shared-memory or journal files, are refused.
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
/// Longer response IDs are represented by a UTF-8 prefix and a digest.
const MAX_RESPONSE_ID_BYTES: usize = 128;
const RESPONSE_ID_FIELDS: [u64; 3] = [11, 12, 7];
/// A database being written waits this long, then is reported busy.
const BUSY_MS: u64 = 100;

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

    fn text(&self, n: u64) -> &str {
        self.bytes(n)
            .and_then(|b| std::str::from_utf8(b).ok())
            .map(str::trim)
            .unwrap_or_default()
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
    /// `<session>:<table>:<rowid>:<slot>` (slot `p`, or `r0`, `r1`, … for retries), for a call
    /// with no response id.
    fallback_id: String,
    model_id: u64,
    /// `agy`'s own name for this call's model, if it gave one.
    name: String,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
}

fn response_key(id: &str) -> String {
    if id.len() <= MAX_RESPONSE_ID_BYTES {
        return id.to_owned();
    }
    let mut end = MAX_RESPONSE_ID_BYTES;
    while !id.is_char_boundary(end) {
        end -= 1;
    }
    // The digest suffix keeps this representation longer than any literal key.
    format!("{}:sha256:{:x}", &id[..end], Sha256::digest(id.as_bytes()))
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
    /// Not a conversation (another app's file, too large, a link, damaged).
    NotConversation,
    /// A readable SQLite database with none of `agy`'s tables yet (a conversation just created):
    /// no calls.
    NoTables,
    /// Locked or being written right now.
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
        .map(|f| model_name(&model.text(*f).chars().take(128).collect::<String>()))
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
            keys: RESPONSE_ID_FIELDS
                .into_iter()
                .map(|field| usage.text(field))
                .filter(|k| !k.is_empty())
                .map(response_key)
                .collect(),
            fallback_id: format!("{session}:{source}:{rowid}:{slot}"),
            model_id,
            name: if model_id == entry_id {
                name.clone()
            } else {
                String::new()
            },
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

/// Reads one conversation database.
fn read_database(path: &Path, session: &str) -> Read {
    if !safe_files(path) {
        return Read::NotConversation;
    }
    match read_database_inner(path, session) {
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

fn read_database_inner(path: &Path, session: &str) -> rusqlite::Result<Option<Db>> {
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
    let _ = conn.execute_batch("COMMIT");
    Ok(Some(out))
}

// ------------------------------------------------------------------------- merging

/// One model call, merged from every row that recorded it.
#[derive(Debug, Clone)]
struct Merged {
    /// Response keys and row ids: how this call is recognised again.
    ids: Vec<String>,
    model_id: u64,
    name: String,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
}

/// The same call recorded in several rows (a generation and its step) is one call: the largest
/// counts and a concrete model name win.
fn merge(candidates: Vec<Candidate>) -> Vec<Merged> {
    fn root(parents: &mut [usize], mut i: usize) -> usize {
        while parents[i] != i {
            parents[i] = parents[parents[i]];
            i = parents[i];
        }
        i
    }

    // Resolve every alias before accumulating usage, including links between earlier groups.
    // The smallest row index names each group, so aggregation keeps the original row order.
    let mut parents: Vec<usize> = (0..candidates.len()).collect();
    let mut first_keys = vec![[true; RESPONSE_ID_FIELDS.len()]; candidates.len()];
    let mut by_key: HashMap<&str, usize> = HashMap::new();
    for (i, c) in candidates.iter().enumerate() {
        for (key, first) in c.keys.iter().zip(&mut first_keys[i]) {
            if let Some(other) = by_key.insert(key, i) {
                *first = false;
                let left = root(&mut parents, i);
                let right = root(&mut parents, other);
                parents[left.max(right)] = left.min(right);
            }
        }
    }
    drop(by_key);

    let mut merged: Vec<Merged> = Vec::new();
    let mut group_indices = vec![None::<usize>; candidates.len()];
    for (i, c) in candidates.into_iter().enumerate() {
        let group = root(&mut parents, i);
        let keys = c
            .keys
            .into_iter()
            .zip(first_keys[i])
            .filter_map(|(key, first)| first.then_some(key));
        match group_indices[group] {
            Some(i) => {
                let m = &mut merged[i];
                m.input = m.input.max(c.input);
                m.output = m.output.max(c.output);
                m.reasoning = m.reasoning.max(c.reasoning);
                m.cache_read = m.cache_read.max(c.cache_read);
                m.cache_write = m.cache_write.max(c.cache_write);
                if !concrete(&m.name) && (concrete(&c.name) || m.name.is_empty()) {
                    m.name = c.name;
                    if c.model_id != 0 {
                        m.model_id = c.model_id;
                    }
                }
                if m.model_id == 0 {
                    m.model_id = c.model_id;
                }
                m.ids.push(c.fallback_id);
                m.ids.extend(keys);
            }
            None => {
                group_indices[group] = Some(merged.len());
                let mut ids: Vec<_> = keys.collect();
                ids.push(c.fallback_id);
                merged.push(Merged {
                    ids,
                    model_id: c.model_id,
                    name: c.name,
                    input: c.input,
                    output: c.output,
                    reasoning: c.reasoning,
                    cache_read: c.cache_read,
                    cache_write: c.cache_write,
                });
            }
        }
    }
    merged
}

/// The call's model: `agy`'s own concrete name, else the name learned for its id in another row,
/// else the known-id table (unless names for that id disagree), else whatever name it had.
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
    /// How this call is recognised again: response keys and row ids.
    pub ids: Vec<String>,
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

/// The model calls in one conversation database, each once. A readable
/// SQLite database with none of `agy`'s tables yet has no calls; a file that is not a database,
/// is too large or is a link (or has one beside it) is `NotConversation`.
pub fn conversation_calls(path: &Path) -> Result<Vec<Call>, Unread> {
    let session = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let db = match read_database(path, &session) {
        Read::Ok(db) => db,
        Read::NoTables => return Ok(Vec::new()),
        Read::NotConversation => return Err(Unread::NotConversation),
        Read::Busy => return Err(Unread::Busy),
    };
    Ok(merge(db.candidates)
        .into_iter()
        .map(|m| Call {
            model: model_for(&m, &db.names),
            ids: m.ids,
            input: m.input,
            output: m.output,
            reasoning: m.reasoning,
            cache_read: m.cache_read,
            cache_write: m.cache_write,
        })
        .collect())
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

    /// The models of a conversation's calls.
    fn models(path: &Path) -> Vec<Option<String>> {
        conversation_calls(path)
            .unwrap()
            .into_iter()
            .map(|c| c.model)
            .collect()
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
    fn an_alias_chain_keeps_usage_and_ids_from_each_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calls.db");
        let conn = db(&path);
        for (i, row) in [
            usage(1016, 7, 0, 0, 0, "first"),
            usage(1016, 0, 3, 0, 0, "second").text(7, "second-alias"),
            usage(1016, 0, 0, 5, 0, "third"),
            usage(1016, 7, 0, 0, 0, "first").text(12, "second"),
            usage(1016, 0, 0, 5, 0, "third").text(12, "second-alias"),
        ]
        .into_iter()
        .enumerate()
        {
            put(
                &conn,
                "gen_metadata",
                "data",
                i as i64,
                &generation(1016, "Gemini 3.1 Pro", T, row),
            );
        }
        let calls = conversation_calls(&path).unwrap();
        assert_eq!(calls.len(), 1);
        let call = &calls[0];
        assert_eq!((call.input, call.output, call.cache_read), (7, 3, 5));
        for id in ["first", "second", "second-alias", "third"] {
            assert!(call.ids.iter().any(|existing| existing == id));
        }
        assert_eq!(
            call.ids
                .iter()
                .filter(|id| id.starts_with("calls:gen:"))
                .count(),
            5
        );
    }

    #[test]
    fn long_response_ids_remain_distinct_and_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calls.db");
        let conn = db(&path);
        let literal = "r".repeat(MAX_RESPONSE_ID_BYTES);
        let prefix = format!("{}💡{}", &literal[1..], "r".repeat(8 * 1024));
        let first = format!("{prefix}a");
        let second = format!("{prefix}b");
        for (row, id, input) in [
            (1, &first, 2),
            (2, &second, 3),
            (3, &first, 2),
            (4, &literal, 4),
        ] {
            put(
                &conn,
                "gen_metadata",
                "data",
                row,
                &generation(1016, "", T, usage(1016, input, 0, 0, 0, id).text(12, id)),
            );
        }
        let calls = conversation_calls(&path).unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls.iter().map(|call| call.input).sum::<u64>(), 9);
        assert!(calls[2].ids.contains(&literal));
        assert_ne!(calls[0].ids[0], calls[1].ids[0]);
        for (call, row_count) in calls.iter().take(2).zip([2, 1]) {
            assert_eq!(call.ids.len(), row_count + 1);
            let key = &call.ids[0];
            assert!(key.len() > MAX_RESPONSE_ID_BYTES);
            assert!(key.len() <= MAX_RESPONSE_ID_BYTES + ":sha256:".len() + 64);
            assert!(key.starts_with(&format!("{}:sha256:", &literal[1..])));
        }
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
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("conv-a.db");
        let c = db(&path);
        // The same call in both tables: the generation row knows less (no name, smaller counts).
        // The merged call keeps the most of each.
        put(
            &c,
            "gen_metadata",
            "data",
            1,
            &generation(1016, "", T, usage(1016, 90, 40, 0, 10, "r-1")),
        );
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(
                1016,
                "Gemini 3.1 Pro",
                T,
                usage(1016, 100, 40, 500, 10, "r-1"),
            ),
        );
        // Another call whose model id appears without a name: named from the other row.
        put(
            &c,
            "steps",
            "metadata",
            2,
            &step(1016, "", T, usage(0, 7, 3, 0, 0, "r-2")),
        );
        // An id never named anywhere and not in the table.
        put(
            &c,
            "steps",
            "metadata",
            3,
            &step(9_999, "", T, usage(9_999, 1, 1, 0, 0, "r-3")),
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
                T,
                usage(312, 2, 2, 0, 0, "r-4"),
            ),
        );
        // A row that is not protobuf at all is skipped quietly.
        put(&c, "steps", "metadata", 5, &[0xff, 0xff, 0xff]);
        drop(c);

        let calls = conversation_calls(&path).unwrap();
        let names: Vec<Option<&str>> = calls.iter().map(|c| c.model.as_deref()).collect();
        assert_eq!(
            names,
            [
                Some("gemini-3.1-pro"),
                Some("gemini-3.1-pro"),
                None,
                Some("gemini-2.5-flash")
            ]
        );
        let first = &calls[0];
        assert!(first.ids.contains(&"r-1".to_owned()));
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
        // Next to a generation that names model 1532, it is named from there.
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
        let named = models(&named);
        assert_eq!(named.len(), 2);
        assert!(
            named.iter().all(|m| m.as_deref() == Some("gemini-4-neon")),
            "{named:?}"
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
    fn the_lesser_row_of_a_call_never_hides_the_better_one() {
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
        assert!(first.ids.contains(&"r".to_owned()));
        assert_eq!(calls[1].model, None, "an unknown id names no model");
        assert_eq!(calls[1].ids, vec!["s-1:step:2:p".to_owned()]);
        assert_eq!(
            conversation_calls(&home.path().join("missing.db")),
            Err(Unread::NotConversation)
        );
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
    fn a_wal_database_being_written_is_read_and_a_locked_one_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live.db");
        let c = db(&live);
        c.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "Gemini 3.1 Pro", T, usage(1016, 5, 5, 0, 0, "w-1")),
        );
        // Rows still only in the WAL are read while the writer stays open.
        assert_eq!(conversation_calls(&live).unwrap().len(), 1);
        put(
            &c,
            "steps",
            "metadata",
            2,
            &step(1016, "", T, usage(1016, 5, 5, 0, 0, "w-2")),
        );
        assert_eq!(conversation_calls(&live).unwrap().len(), 2);

        // Locked exclusively by its writer: busy, without a stall.
        let path = dir.path().join("locked.db");
        let locked = db(&path);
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
        let started = std::time::Instant::now();
        assert_eq!(conversation_calls(&path), Err(Unread::Busy));
        assert!(started.elapsed() < Duration::from_secs(5));
        locked.execute_batch("COMMIT;").unwrap();
        drop(locked);
        assert_eq!(
            conversation_calls(&path).unwrap().len(),
            1,
            "read once it is free"
        );
    }
    #[cfg(unix)]
    #[test]
    fn a_database_or_wal_that_is_a_link_is_refused() {
        use std::os::unix::fs::symlink;
        let elsewhere = tempfile::tempdir().unwrap();
        let target = elsewhere.path().join("x.db");
        put(
            &db(&target),
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "x-1")),
        );
        let dir = tempfile::tempdir().unwrap();
        // The database is a link.
        symlink(&target, dir.path().join("x.db")).unwrap();
        assert_eq!(
            conversation_calls(&dir.path().join("x.db")),
            Err(Unread::NotConversation)
        );
        // The database is real, its WAL is a link.
        let w = dir.path().join("w.db");
        put(
            &db(&w),
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "w-1")),
        );
        assert_eq!(conversation_calls(&w).unwrap().len(), 1);
        std::fs::write(elsewhere.path().join("w.db-wal"), b"").unwrap();
        symlink(elsewhere.path().join("w.db-wal"), sibling(&w, "-wal")).unwrap();
        assert_eq!(conversation_calls(&w), Err(Unread::NotConversation));
    }
    #[test]
    fn a_row_larger_than_the_cap_is_skipped_without_loading_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.db");
        let c = db(&path);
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
        assert_eq!(conversation_calls(&path).unwrap().len(), 1);
    }
}

#[cfg(test)]
mod response_identity_tests;
