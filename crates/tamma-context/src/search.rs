//! Rebuildable SQLite FTS5 full-text search index over Store B records.
//!
//! Inspired by `Hamza-Labs-Core/Global-Context` (`search_index.sh` + `gc-query reindex`):
//! the append-only `.seg`/`.zst` segment files and deduplicated blobs remain the sole source
//! of truth, while `search_meta` + `search_fts` inside each project's `index.sqlite` provide
//! sub-10 ms full-text search across every turn, provider, tool call, error, and decision.
//! Dropping and rebuilding `search_meta`/`search_fts` from disk segments is always lossless.

use rusqlite::{params, Connection, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Result;
use crate::names::{ContextRef, ThreadKey};
use crate::record::Record;

/// Schema DDL for the per-project FTS5 search tables (idempotent, schema v2).
pub(crate) const SEARCH_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS search_meta (
    rowid INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_key TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    turn_id TEXT,
    workflow_id TEXT,
    stage_id TEXT,
    provider_instance_id TEXT,
    model TEXT,
    snippet TEXT NOT NULL DEFAULT '',
    UNIQUE(thread_key, seq)
);
CREATE INDEX IF NOT EXISTS search_meta_at ON search_meta (at_ms DESC);
CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING fts5(content);
";

/// Maximum searchable content bytes extracted per record for FTS5 indexing.
const MAX_INDEXED_BYTES: usize = 16 * 1024;
/// Maximum snippet characters stored alongside each indexed record.
const MAX_SNIPPET_CHARS: usize = 240;

/// Query parameters for [`crate::ContextStore::search`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchQuery {
    /// Scope search to one project; `None` searches every project in Store B.
    pub project_id: Option<String>,
    /// Free-text search query (safely escaped for FTS5).
    pub query: String,
    /// Maximum hits to return (clamped to `1..=100`, default `20`).
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    20
}

/// One full-text search hit across Store B.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub project_id: String,
    pub thread_key: String,
    pub seq: u64,
    pub kind: String,
    pub at_ms: i64,
    pub turn_id: Option<String>,
    pub workflow_id: Option<String>,
    pub stage_id: Option<String>,
    pub provider_instance_id: Option<String>,
    pub model: Option<String>,
    pub snippet: String,
    pub context_ref: String,
}

/// Result of [`crate::ContextStore::reindex`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReindexReport {
    pub projects: usize,
    pub records_indexed: usize,
}

/// One thread summary from [`crate::ContextStore::list_threads`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub project_id: String,
    pub thread_key: String,
    pub workflow_id: Option<String>,
    pub thread_id: Option<String>,
    pub stage_id: Option<String>,
    pub record_count: u64,
    pub created_ms: i64,
    pub last_ms: i64,
}

/// Extracts already-redacted searchable text from a Store B [`Record`].
///
/// Covers user prompts/inputs, assistant output text, tool names + inputs + outputs/errors,
/// blob stub heads, and provider/model/stage metadata. Note that large fields exceeding the
/// 4 KiB blob threshold (`prompt`, `output`, `tool_calls`) are stored as deduplicated blobs
/// and indexed by their stored `head` preview rather than the full blob payload.
pub(crate) fn extract_searchable_content(rec: &Record) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut total_bytes = 0usize;

    let mut push = |text: &str| {
        let trimmed = text.trim();
        if trimmed.is_empty() || total_bytes >= MAX_INDEXED_BYTES {
            return;
        }
        let room = MAX_INDEXED_BYTES - total_bytes;
        let slice = cut_bytes(trimmed, room);
        if !slice.is_empty() {
            total_bytes += slice.len() + 1;
            parts.push(slice.to_owned());
        }
    };

    if let Some(stage) = &rec.stage_id {
        push(stage);
    }
    if let Some(provider) = &rec.provider_instance_id {
        push(provider);
    }
    if let Some(model) = &rec.model {
        push(model);
    }

    collect_value_text(&rec.data, &mut push, 0);
    parts.join("\n")
}

fn collect_value_text(val: &Value, push: &mut impl FnMut(&str), depth: usize) {
    if depth > 6 {
        return;
    }
    match val {
        Value::String(s) => push(s),
        Value::Array(items) => {
            for item in items.iter().take(64) {
                collect_value_text(item, push, depth + 1);
            }
        }
        Value::Object(map) => {
            // For a blob stub (`{$blob, bytes, head}`), index only the human-readable `head` preview.
            if map.contains_key("$blob") {
                if let Some(head) = map.get("head").and_then(Value::as_str) {
                    push(head);
                }
                return;
            }
            // Prioritize high-signal fields first so budget goes to prompts, outputs, and tools.
            const PRIORITY: [&str; 12] = [
                "prompt",
                "input",
                "text",
                "output",
                "summary",
                "error",
                "tool_name",
                "name",
                "tool_calls",
                "files_changed",
                "result",
                "events",
            ];
            for key in PRIORITY {
                if let Some(v) = map.get(key) {
                    collect_value_text(v, push, depth + 1);
                }
            }
            for (k, v) in map {
                if PRIORITY.contains(&k.as_str()) {
                    continue;
                }
                collect_value_text(v, push, depth + 1);
            }
        }
        _ => {}
    }
}

/// Builds a concise single-line preview snippet from extracted content.
pub(crate) fn build_snippet(content: &str) -> String {
    let collapsed: String = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = collapsed.chars().take(MAX_SNIPPET_CHARS).collect();
    if collapsed.chars().count() > MAX_SNIPPET_CHARS {
        out.push('…');
    }
    out
}

/// Escapes an arbitrary user query string into a safe FTS5 MATCH expression.
///
/// Each whitespace-separated term is quoted (with internal `"` doubled) and given a prefix
/// wildcard when purely alphanumeric/underscore, preventing SQLite FTS5 syntax errors on
/// punctuation like `-`, `:`, `/`, `(`, `)`, or boolean keywords.
pub(crate) fn fts5_safe_query(raw: &str) -> Option<String> {
    let terms: Vec<String> = raw
        .split_whitespace()
        .filter_map(|tok| {
            let cleaned = tok.trim();
            if cleaned.is_empty() {
                return None;
            }
            let escaped = cleaned.replace('"', "\"\"");
            let simple = cleaned
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if simple && cleaned.len() >= 2 {
                Some(format!("\"{escaped}\"*"))
            } else {
                Some(format!("\"{escaped}\""))
            }
        })
        .take(16)
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

/// Indexes (or re-indexes) one [`Record`] into `search_meta` and `search_fts` within `tx`.
pub(crate) fn index_record(tx: &Transaction<'_>, rec: &Record) -> Result<()> {
    let content = extract_searchable_content(rec);
    if content.is_empty() {
        return Ok(());
    }
    let snippet = build_snippet(&content);
    // Delete any prior row for `(thread_key, seq)` so re-indexing never orphans FTS entries.
    if let Ok(existing_rowid) = tx.query_row(
        "SELECT rowid FROM search_meta WHERE thread_key = ?1 AND seq = ?2",
        params![rec.thread_key.as_str(), rec.seq],
        |r| r.get::<_, i64>(0),
    ) {
        tx.execute("DELETE FROM search_fts WHERE rowid = ?1", [existing_rowid])?;
        tx.execute("DELETE FROM search_meta WHERE rowid = ?1", [existing_rowid])?;
    }
    tx.execute(
        "INSERT INTO search_meta
         (thread_key, seq, kind, at_ms, turn_id, workflow_id, stage_id, provider_instance_id, model, snippet)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            rec.thread_key.as_str(),
            rec.seq,
            rec.kind,
            rec.at_ms,
            rec.turn_id,
            rec.workflow_id,
            rec.stage_id,
            rec.provider_instance_id,
            rec.model,
            snippet,
        ],
    )?;
    let rowid = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO search_fts (rowid, content) VALUES (?1, ?2)",
        params![rowid, content],
    )?;
    Ok(())
}

/// Removes FTS5 rows for a deleted segment's records.
pub(crate) fn delete_search_for_segment(
    tx: &Transaction<'_>,
    dir: &str,
    first: u64,
    offset: u64,
) -> Result<()> {
    let rowids: Vec<i64> = {
        let mut stmt = tx.prepare(
            "SELECT m.rowid FROM search_meta m
             JOIN records r ON r.thread_key = m.thread_key AND r.seq = m.seq
             WHERE r.thread_key = (SELECT thread_key FROM threads WHERE dir = ?1)
               AND r.segment_first_seq = ?2 AND r.offset >= ?3",
        )?;
        let rows = stmt.query_map(params![dir, first, offset], |r| r.get::<_, i64>(0))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    for id in rowids {
        tx.execute("DELETE FROM search_fts WHERE rowid = ?1", [id])?;
        tx.execute("DELETE FROM search_meta WHERE rowid = ?1", [id])?;
    }
    Ok(())
}

/// Runs a full-text search against one project's `index.sqlite`, returning `(bm25_score, hit)`
/// ordered by relevance (`bm25` ascending; more negative is more relevant) then recency.
pub(crate) fn search_project_ranked(
    conn: &Connection,
    project_id: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<(f64, SearchHit)>> {
    let Some(fts_query) = fts5_safe_query(query) else {
        return Ok(Vec::new());
    };
    let limit = limit.clamp(1, 100) as i64;
    let mut stmt = conn.prepare(
        "SELECT m.thread_key, m.seq, m.kind, m.at_ms, m.turn_id, m.workflow_id, m.stage_id,
                m.provider_instance_id, m.model, m.snippet, bm25(search_fts)
         FROM search_fts f
         JOIN search_meta m ON m.rowid = f.rowid
         WHERE search_fts MATCH ?1
         ORDER BY bm25(search_fts) ASC, m.at_ms DESC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![fts_query, limit], |r| {
        let thread_key: String = r.get(0)?;
        let seq: u64 = r.get(1)?;
        let rank: f64 = r.get(10)?;
        let ctx_ref = ContextRef {
            project_id: project_id.to_owned(),
            thread_key: ThreadKey::from_stored(thread_key.clone()),
            seq,
        }
        .to_string();
        Ok((
            rank,
            SearchHit {
                project_id: project_id.to_owned(),
                thread_key,
                seq,
                kind: r.get(2)?,
                at_ms: r.get(3)?,
                turn_id: r.get(4)?,
                workflow_id: r.get(5)?,
                stage_id: r.get(6)?,
                provider_instance_id: r.get(7)?,
                model: r.get(8)?,
                snippet: r.get(9)?,
                context_ref: ctx_ref,
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Runs a full-text search against one project's `index.sqlite`.
#[allow(dead_code)]
pub(crate) fn search_project(
    conn: &Connection,
    project_id: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<SearchHit>> {
    Ok(search_project_ranked(conn, project_id, query, limit)?
        .into_iter()
        .map(|(_, hit)| hit)
        .collect())
}

fn cut_bytes(text: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}
