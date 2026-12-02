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
//! cache reads (5), thinking (9 and 10) and the response ids (11, 12, 7) that let the same call
//! seen in both tables count once.
//!
//! **This is `agy`'s private on-disk format.** Everything here fails quietly: a database that is
//! locked, partly written, in another shape or simply not a conversation (such as the
//! `conversation_summaries.db` index) gives no records and never an error. Files are opened
//! read-only, links are never followed, and nothing read here leaves this computer.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::OpenFlags;

/// Index databases that hold no usage.
const INDEX_DATABASES: &[&str] = &["conversation_summaries.db"];
/// How deep below a root conversations are looked for.
const MAX_DEPTH: usize = 4;
/// Databases read per scan, at most.
const MAX_FILES: usize = 20_000;
/// A database being written waits this long, then is skipped for this scan.
const BUSY_MS: u64 = 100;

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

#[derive(Debug, Clone)]
struct Candidate {
    keys: Vec<String>,
    session: String,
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

#[derive(Debug, Clone, Default)]
struct DbUsage {
    candidates: Vec<Candidate>,
    /// Concrete names seen per model id (`None` when they disagree).
    names: HashMap<u64, Option<String>>,
}

fn remember(names: &mut HashMap<u64, Option<String>>, id: u64, name: &str) {
    if id == 0 || !concrete(name) {
        return;
    }
    names
        .entry(id)
        .and_modify(|seen| {
            if seen.as_deref() != Some(name) {
                *seen = None;
            }
        })
        .or_insert_with(|| Some(name.to_owned()));
}

/// Reads one row's model calls. `step`: a `steps.metadata` row, else `gen_metadata.data`.
fn row_calls(blob: &[u8], step: bool, session: &str, row: usize, out: &mut DbUsage) {
    let Some(root) = Msg::decode(blob) else {
        return;
    };
    let data = if step { Some(root) } else { root.msg(1) };
    let Some(data) = data else { return };
    let model = if step { data.msg(24) } else { None };
    let model = model.as_ref().unwrap_or(&data);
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
    let retries = data
        .all_bytes(retry_field)
        .filter_map(Msg::decode)
        .filter_map(|r| r.msg(2));
    let source = if step { "step" } else { "gen" };
    for (n, usage) in primary.into_iter().chain(retries).enumerate() {
        let model_id = match usage.uint(1) {
            0 => entry_id,
            id => id,
        };
        let thinking = usage.uint(9).saturating_add(usage.uint(10));
        let total_out = usage.uint(3).max(thinking);
        let reasoning = usage.uint(9).min(total_out);
        let c = Candidate {
            keys: [11, 12, 7]
                .iter()
                .map(|k| usage.text(*k))
                .filter(|k| !k.is_empty())
                .collect(),
            session: session.to_owned(),
            fallback_id: format!("{session}:{source}:{row}:{n}"),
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

fn open_read_only(path: &Path) -> Option<rusqlite::Connection> {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::from_millis(BUSY_MS))
        .ok()?;
    Some(conn)
}

/// Reads one conversation database; `None` when it is not one or cannot be read right now.
fn read_database(path: &Path, session: &str) -> Option<DbUsage> {
    let conn = open_read_only(path)?;
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .ok()?;
    let tables: HashSet<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .ok()?
        .filter_map(Result::ok)
        .collect();
    drop(stmt);
    if !tables.contains("gen_metadata") && !tables.contains("steps") {
        return None;
    }
    // One consistent view of a database that is still being written.
    conn.execute_batch("BEGIN").ok()?;
    let mut out = DbUsage::default();
    let mut read = |sql: &str, step: bool| -> Option<()> {
        let mut stmt = conn.prepare(sql).ok()?;
        let mut rows = stmt.query([]).ok()?;
        let mut n = 0;
        while let Some(row) = rows.next().ok()? {
            if let Ok(rusqlite::types::ValueRef::Blob(b)) = row.get_ref(0) {
                row_calls(b, step, session, n, &mut out);
            }
            n += 1;
        }
        Some(())
    };
    if tables.contains("gen_metadata") {
        read("SELECT data FROM gen_metadata ORDER BY rowid", false)?;
    }
    if tables.contains("steps") {
        // Older layouts have no `metadata` column: no step usage, not an error.
        let _ = read(
            "SELECT metadata FROM steps WHERE metadata IS NOT NULL ORDER BY rowid",
            true,
        );
    }
    let conversation_ms = tables
        .contains("trajectory_metadata_blob")
        .then(|| {
            conn.query_row("SELECT data FROM trajectory_metadata_blob", [], |r| {
                r.get::<_, Vec<u8>>(0)
            })
            .ok()
        })
        .flatten()
        .and_then(|b| Msg::decode(&b)?.msg(2)?.time_ms());
    let _ = conn.execute_batch("COMMIT");
    if let Some(at) = conversation_ms {
        for c in out.candidates.iter_mut().filter(|c| c.at_ms.is_none()) {
            c.at_ms = Some(at);
        }
    }
    Some(out)
}

// ------------------------------------------------------------------------- scanning

/// Size, modified and changed times of the database and its WAL: new rows land in the WAL.
type Fingerprint = [(u64, i128, i128); 2];

fn stamp(path: &Path) -> (u64, i128, i128) {
    let Ok(m) = std::fs::metadata(path) else {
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
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    [stamp(path), stamp(Path::new(&wal))]
}

fn modified_ms(path: &Path) -> i64 {
    stamp(path).1.div_euclid(1_000_000).try_into().unwrap_or(0)
}

/// The folders `agy` keeps conversations in for this user: `ANTIGRAVITY_DATA_DIR` (comma
/// separated) when set, else `~/.gemini/antigravity{,-cli,-ide,-backup}` and
/// `~/.config/antigravity`. Each root's `conversations` folder is used when it has one.
pub fn history_roots(home: Option<&Path>, data_dir: Option<&str>) -> Vec<PathBuf> {
    let configured: Vec<PathBuf> = data_dir
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| match (s.strip_prefix("~/"), home) {
            (Some(rest), Some(h)) => Some(h.join(rest)),
            _ => Some(PathBuf::from(s)).filter(|p| p.is_absolute()),
        })
        .collect();
    let roots = if configured.is_empty() {
        let Some(home) = home.filter(|h| h.is_absolute()) else {
            return Vec::new();
        };
        let mut v: Vec<PathBuf> = [
            "antigravity",
            "antigravity-cli",
            "antigravity-ide",
            "antigravity-backup",
        ]
        .iter()
        .map(|n| home.join(".gemini").join(n))
        .collect();
        v.push(home.join(".config").join("antigravity"));
        v
    } else {
        configured
    };
    let mut seen = HashSet::new();
    roots
        .into_iter()
        .map(|r| {
            let nested = r.join("conversations");
            if nested.is_dir() {
                nested
            } else {
                r
            }
        })
        .filter(|r| seen.insert(std::fs::canonicalize(r).unwrap_or_else(|_| r.clone())))
        .collect()
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH || out.len() >= MAX_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        // `DirEntry::file_type` does not follow links: a link is neither a file nor a folder.
        let Ok(ft) = e.file_type() else { continue };
        let path = e.path();
        if ft.is_dir() {
            walk(&path, depth + 1, out);
        } else if ft.is_file() {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".db") && !INDEX_DATABASES.contains(&name.as_ref()) {
                out.push(path);
            }
        }
        if out.len() >= MAX_FILES {
            return;
        }
    }
}

/// Reads `agy`'s conversation databases, re-reading only those that changed since the last scan.
#[derive(Debug, Default)]
pub struct AntigravityUsageReader {
    cache: HashMap<PathBuf, (Fingerprint, Option<DbUsage>)>,
    /// Databases actually opened, over the reader's life.
    reads: usize,
}

impl AntigravityUsageReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every model call at or after `since_ms` in the databases below `roots`, oldest first.
    pub fn scan(&mut self, roots: &[PathBuf], since_ms: i64) -> Vec<AntigravityUsageRecord> {
        let mut files = Vec::new();
        for root in roots {
            // A root itself may not be a link either.
            if std::fs::symlink_metadata(root).is_ok_and(|m| m.is_dir()) {
                walk(root, 0, &mut files);
            }
        }
        let mut visited = HashSet::new();
        let mut dbs: Vec<(DbUsage, i64)> = Vec::new();
        for path in files {
            let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if !visited.insert(canonical.clone()) {
                continue;
            }
            let print = fingerprint(&path);
            let data = match self.cache.get(&canonical) {
                Some((p, data)) if *p == print => data.clone(),
                _ => {
                    let session = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    self.reads += 1;
                    let data = read_database(&path, &session);
                    // A busy database is tried again next scan rather than cached as empty.
                    if data.is_some() {
                        self.cache.insert(canonical, (print, data.clone()));
                    }
                    data
                }
            };
            if let Some(d) = data {
                dbs.push((d, modified_ms(&path)));
            }
        }
        self.cache.retain(|k, _| visited.contains(k));
        resolve(dbs, since_ms)
    }
}

/// Names each call's model, merges calls seen more than once, and keeps those since `since_ms`.
fn resolve(dbs: Vec<(DbUsage, i64)>, since_ms: i64) -> Vec<AntigravityUsageRecord> {
    let mut learned: HashMap<u64, Option<String>> = HashMap::new();
    for (db, _) in &dbs {
        for (id, name) in &db.names {
            match name {
                Some(n) => remember(&mut learned, *id, n),
                None => {
                    learned.insert(*id, None);
                }
            }
        }
    }
    let known: BTreeMap<u64, &str> = KNOWN_MODEL_IDS.iter().copied().collect();
    let mut merged: Vec<(AntigravityUsageRecord, bool)> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for (db, fallback_ms) in dbs {
        for c in db.candidates {
            let model = if concrete(&c.name) {
                c.name.clone()
            } else if let Some(Some(n)) = learned.get(&c.model_id) {
                n.clone()
            } else if let Some(n) = known.get(&c.model_id).filter(|_| {
                // Names that disagree for this id mean the table may be stale for it.
                !matches!(learned.get(&c.model_id), Some(None))
            }) {
                (*n).to_owned()
            } else if !c.name.is_empty() {
                c.name.clone()
            } else if c.model_id > 0 {
                format!("antigravity-model-{}", c.model_id)
            } else {
                "antigravity-unknown".to_owned()
            };
            let rec = AntigravityUsageRecord {
                id: c
                    .keys
                    .first()
                    .map_or_else(|| c.fallback_id.clone(), |k| format!("agy:{k}")),
                session: c.session.clone(),
                at_ms: c.at_ms.unwrap_or(fallback_ms),
                model,
                input: c.input,
                output: c.output,
                reasoning: c.reasoning,
                cache_read: c.cache_read,
                cache_write: c.cache_write,
            };
            let timed = c.at_ms.is_some();
            match c.keys.iter().find_map(|k| by_key.get(k).copied()) {
                Some(i) => {
                    let (seen, seen_timed) = &mut merged[i];
                    seen.input = seen.input.max(rec.input);
                    seen.output = seen.output.max(rec.output);
                    seen.reasoning = seen.reasoning.max(rec.reasoning);
                    seen.cache_read = seen.cache_read.max(rec.cache_read);
                    seen.cache_write = seen.cache_write.max(rec.cache_write);
                    if !concrete(&seen.model) && concrete(&rec.model) {
                        seen.model = rec.model;
                    }
                    if timed && (!*seen_timed || rec.at_ms < seen.at_ms) {
                        seen.at_ms = rec.at_ms;
                        *seen_timed = true;
                    }
                    for k in c.keys {
                        by_key.insert(k, i);
                    }
                }
                None => {
                    for k in c.keys {
                        by_key.insert(k, merged.len());
                    }
                    merged.push((rec, timed));
                }
            }
        }
    }
    let mut out: Vec<AntigravityUsageRecord> = merged
        .into_iter()
        .map(|(r, _)| r)
        .filter(|r| r.at_ms >= since_ms)
        .collect();
    out.sort_by(|a, b| a.at_ms.cmp(&b.at_ms).then_with(|| a.id.cmp(&b.id)));
    out
}

/// One model call in a single conversation, with its model named from that conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// `agy`'s response ids; the same call can appear in both tables.
    pub keys: Vec<String>,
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

/// The model calls in one conversation database, each once; `None` when it cannot be read.
pub fn conversation_calls(path: &Path) -> Option<Vec<Call>> {
    let session = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let data = read_database(path, &session)?;
    let known: BTreeMap<u64, &str> = KNOWN_MODEL_IDS.iter().copied().collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for c in data.candidates {
        if c.keys.iter().any(|k| !seen.insert(k.clone())) {
            continue;
        }
        let model = if concrete(&c.name) {
            Some(c.name)
        } else {
            match data.names.get(&c.model_id) {
                Some(Some(n)) => Some(n.clone()),
                Some(None) => None,
                None => known.get(&c.model_id).map(|n| (*n).to_owned()),
            }
        };
        out.push(Call {
            keys: c.keys,
            at_ms: c.at_ms,
            model,
            input: c.input,
            output: c.output,
            reasoning: c.reasoning,
            cache_read: c.cache_read,
            cache_write: c.cache_write,
        });
    }
    Some(out)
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
    fn reads_both_tables_counts_each_call_once_and_names_models() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("conversations");
        let c = db(&root.join("conv-a.db"));
        // The same call in both tables (same response id): counted once, at the larger counts.
        put(
            &c,
            "gen_metadata",
            "data",
            1,
            &generation(
                1016,
                "Gemini 3.1 Pro",
                T + 1_000,
                usage(1016, 100, 40, 500, 10, "r-1"),
            ),
        );
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "", T + 1_500, usage(1016, 100, 40, 500, 10, "r-1")),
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

        let mut reader = AntigravityUsageReader::new();
        let got = reader.scan(std::slice::from_ref(&root), T);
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
    fn index_and_foreign_databases_are_skipped() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("antigravity-cli");
        let c = rusqlite::Connection::open({
            std::fs::create_dir_all(&root).unwrap();
            root.join("conversation_summaries.db")
        })
        .unwrap();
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
        let mut reader = AntigravityUsageReader::new();
        assert!(reader.scan(&[root], 0).is_empty());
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
        let mut reader = AntigravityUsageReader::new();
        // Rows still only in the WAL are read while the writer stays open.
        assert_eq!(reader.scan(std::slice::from_ref(&root), 0).len(), 1);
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
        assert_eq!(reader.scan(std::slice::from_ref(&root), 0).len(), 2);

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
        let started = std::time::Instant::now();
        let got = reader.scan(std::slice::from_ref(&root), 0);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(got.len(), 2);
        locked.execute_batch("COMMIT;").unwrap();
        drop(locked);
        assert_eq!(reader.scan(&[root], 0).len(), 3, "read once it is free");
    }

    #[test]
    fn unchanged_databases_are_not_read_again() {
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
        let mut reader = AntigravityUsageReader::new();
        assert_eq!(reader.scan(std::slice::from_ref(&root), 0).len(), 1);
        assert_eq!(reader.reads, 1);
        // Same fingerprint: answered from the cache.
        assert_eq!(reader.scan(std::slice::from_ref(&root), 0).len(), 1);
        assert_eq!(reader.reads, 1);
        std::fs::remove_file(root.join("a.db")).unwrap();
        assert!(reader.scan(&[root], 0).is_empty());
        assert!(reader.cache.is_empty(), "removed files leave the cache");
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let c = db(&elsewhere.path().join("x.db"));
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "", T, usage(1016, 1, 1, 0, 0, "x-1")),
        );
        let root = home.path().join("conversations");
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("x.db"), root.join("x.db")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.join("more")).unwrap();
        assert!(AntigravityUsageReader::new().scan(&[root], 0).is_empty());
    }

    #[test]
    fn history_roots_use_the_data_dir_or_the_usual_folders() {
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(home.path().join(".gemini/antigravity/conversations")).unwrap();
        let roots = history_roots(Some(home.path()), None);
        assert_eq!(roots.len(), 5);
        assert_eq!(
            roots[0],
            home.path().join(".gemini/antigravity/conversations")
        );
        assert_eq!(roots[1], home.path().join(".gemini/antigravity-cli"));
        let roots = history_roots(Some(home.path()), Some(" ~/agy-data , relative ,"));
        assert_eq!(roots, vec![home.path().join("agy-data")]);
        assert!(history_roots(None, None).is_empty());
    }

    #[test]
    fn one_conversation_counts_each_call_once() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("s-1.db");
        let c = db(&path);
        put(
            &c,
            "steps",
            "metadata",
            1,
            &step(1016, "Gemini 3.1 Pro", T, usage(1016, 10, 4, 20, 1, "r")),
        );
        put(
            &c,
            "gen_metadata",
            "data",
            1,
            &generation(1016, "", T, usage(1016, 10, 4, 20, 1, "r")),
        );
        put(
            &c,
            "steps",
            "metadata",
            2,
            &step(4_242, "", T, usage(4_242, 1, 1, 0, 0, "q")),
        );
        let calls = conversation_calls(&path).unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].model.as_deref(), Some("gemini-3.1-pro"));
        assert_eq!((calls[0].output, calls[0].reasoning), (3, 1));
        assert_eq!(calls[1].model, None, "an unknown id names no model");
        assert!(conversation_calls(&home.path().join("missing.db")).is_none());
    }
}
