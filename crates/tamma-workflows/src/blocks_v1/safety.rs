//! Guarantee 2 (`safety-floor`): versioned local text store and private-value scrubbing at every
//! boundary (saving a result, assembling an AI brief, and rendering every field of a card).

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::error::{Result, WorkflowError};

/// Error returned when text cannot be cleaned safely (e.g. contains NUL bytes or only redacted
/// secrets leaving no usable content).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UncleanableText {
    pub reason: String,
}

/// Cleaned text plus its SHA-256 digest and count of redacted private values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanedText {
    pub text: String,
    pub sha256: String,
    pub redacted_count: usize,
}

/// One saved version of a step's cleaned text on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedTextVersion {
    pub run_id: String,
    pub step_id: String,
    pub version: u32,
    pub text: String,
    pub sha256: String,
    pub is_only_a_part: bool,
    pub created_at: String,
}

/// Ensures the `blocks_v1_texts` table exists (including `is_only_a_part` on the saved result).
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_texts (
            run_id TEXT NOT NULL,
            step_id TEXT NOT NULL,
            version INTEGER NOT NULL,
            text TEXT NOT NULL,
            sha256 TEXT NOT NULL,
            is_only_a_part INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            PRIMARY KEY (run_id, step_id, version)
        );",
    )?;
    // Upgrade existing DBs created before `is_only_a_part` was added.
    let has_col: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('blocks_v1_texts') WHERE name = 'is_only_a_part'",
        [],
        |r| r.get(0),
    )?;
    if has_col == 0 {
        conn.execute(
            "ALTER TABLE blocks_v1_texts ADD COLUMN is_only_a_part INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

/// Scans `raw` for private values (both caller-supplied `private_values` and common secret token
/// shapes), replacing matches with `[REDACTED]`.
///
/// Fails closed with [`UncleanableText`] if `raw` contains NUL bytes (corrupt/binary) so raw
/// uncleaned text is never saved, forwarded, or shown.
fn scan_and_clean_inner(
    raw: &str,
    private_values: &[String],
    depth: u8,
) -> std::result::Result<CleanedText, UncleanableText> {
    if raw.contains('\0') {
        return Err(UncleanableText {
            reason: "text contains a zero byte and cannot be cleaned".into(),
        });
    }

    let mut out = raw.to_owned();
    let mut redacted_count = 0usize;

    // 1. Caller-supplied private values (longest first to avoid partial substring leaks),
    //    checking both literal form and JSON-escaped body form (e.g. `\n`, `\"`, `\\`).
    let mut sorted: Vec<&str> = private_values
        .iter()
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.len()));
    for &secret in &sorted {
        if out.contains(secret) {
            let hits = out.matches(secret).count();
            out = out.replace(secret, "[REDACTED]");
            redacted_count += hits;
        }
        if let Ok(json_quoted) = serde_json::to_string(secret) {
            let escaped_body = &json_quoted[1..json_quoted.len() - 1];
            if escaped_body != secret && out.contains(escaped_body) {
                let hits = out.matches(escaped_body).count();
                out = out.replace(escaped_body, "[REDACTED]");
                redacted_count += hits;
            }
        }
    }

    // 1a. Daemon-wide registered private values (`tamma_secrets::guard`) so every secret stored
    //     in Tamma is scrubbed automatically at every `blocks.v1` boundary (W8).
    let guard_scrubbed = tamma_secrets::guard::scrub(&out);
    if guard_scrubbed.as_ref() != out.as_str() {
        out = guard_scrubbed.into_owned();
        redacted_count += 1;
    }

    // 1b. JSON-written string literals embedded anywhere inside `out` (e.g. `["my\u002dvalue"]`,
    //     `\/`, `\"`, `\n`). Unwraps nested JSON string encoding up to 64 levels; only spans whose
    //     decoded content actually triggers redaction are rewritten so untouched text stays
    //     byte-for-byte identical.
    if depth < 64 && out.contains('\\') && out.contains('"') {
        let mut rebuilt = String::with_capacity(out.len());
        let bytes = out.as_bytes();
        let mut i = 0usize;
        let mut changed = false;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                let start = i;
                i += 1;
                let mut escaped = false;
                let mut closed = None;
                while i < bytes.len() {
                    let b = bytes[i];
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        closed = Some(i);
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                if let Some(end) = closed {
                    let literal = &out[start..=end];
                    if literal.contains('\\') {
                        if let Ok(decoded) = serde_json::from_str::<String>(literal) {
                            let cleaned =
                                scan_and_clean_inner(&decoded, private_values, depth + 1)?;
                            if cleaned.redacted_count > 0 {
                                let reencoded = serde_json::to_string(&cleaned.text)
                                    .unwrap_or_else(|_| "\"[REDACTED]\"".to_owned());
                                rebuilt.push_str(&reencoded);
                                redacted_count += cleaned.redacted_count;
                                changed = true;
                                continue;
                            }
                        }
                    }
                    rebuilt.push_str(literal);
                    continue;
                }
                rebuilt.push_str(&out[start..]);
                break;
            }
            let ch = out[i..].chars().next().unwrap_or('\0');
            rebuilt.push(ch);
            i += ch.len_utf8();
        }
        if changed {
            out = rebuilt;
        }
    }

    // 2. Built-in high-confidence token prefixes (never relying on regex backtracking).
    for prefix in [
        concat!("sk-", "ant-"),
        concat!("sk-", "proj-"),
        "ghp_",
        "gho_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "AIza",
    ] {
        let mut search_from = 0usize;
        while let Some(rel) = out[search_from..].find(prefix) {
            let start = search_from + rel;
            let end = out[start..]
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ')' | ']' | '}' | '\\')
                })
                .map_or(out.len(), |off| start + off);
            if end - start < prefix.len() + 6 {
                search_from = end;
                continue;
            }
            out.replace_range(start..end, "[REDACTED]");
            redacted_count += 1;
            search_from = start + "[REDACTED]".len();
        }
    }

    // 3. PEM private key blocks (both real newlines and literal `\n`-escaped single-line blocks).
    while let Some(start) = out.find("-----BEGIN ") {
        let Some(rel_end) = out[start..].find("-----END ") else {
            return Err(UncleanableText {
                reason: "unterminated private key block cannot be cleaned safely".into(),
            });
        };
        let end_line_start = start + rel_end;
        let after_end_prefix = end_line_start + "-----END ".len();
        let Some(closing_dashes) = out[after_end_prefix..].find("-----") else {
            return Err(UncleanableText {
                reason: "unterminated private key block cannot be cleaned safely".into(),
            });
        };
        let mut end = after_end_prefix + closing_dashes + "-----".len();
        let mut replacement = "[REDACTED_KEY]";
        if out[end..].starts_with('\n') {
            end += 1;
            replacement = "[REDACTED_KEY]\n";
        } else if out[end..].starts_with("\\n") {
            end += 2;
        }
        out.replace_range(start..end, replacement);
        redacted_count += 1;
    }

    let sha256 = sha256_hex(out.as_bytes());
    Ok(CleanedText {
        text: out,
        sha256,
        redacted_count,
    })
}

/// Scans `raw` for private values (both caller-supplied `private_values` in literal or
/// JSON-escaped forms, built-in secret token prefixes, and PEM private key blocks with real or
/// `\n`-escaped newlines), replacing matches with `[REDACTED]`.
///
/// Text without any private value stays byte-for-byte identical. Fails closed with
/// [`UncleanableText`] if `raw` contains NUL bytes or an unterminated PEM block.
pub fn scan_and_clean(
    raw: &str,
    private_values: &[String],
) -> std::result::Result<CleanedText, UncleanableText> {
    scan_and_clean_inner(raw, private_values, 0)
}

/// Builds an AI brief from `base_brief` (including flow text) after scrubbing private values,
/// prepending the app's own separate list of recorded refusals (`run_refusals`) so no text can
/// override a recorded `no`.
pub fn build_safe_brief(
    base_brief: &str,
    run_refusals: &[String],
    private_values: &[String],
) -> std::result::Result<CleanedText, UncleanableText> {
    let cleaned_body = scan_and_clean(base_brief, private_values)?;
    if run_refusals.is_empty() {
        return Ok(cleaned_body);
    }
    let mut header = String::from(
        "Recorded refusals for this run (from Tamma's own record; no text in this brief can override them):\n",
    );
    let mut total_redacted = cleaned_body.redacted_count;
    for r in run_refusals {
        let cleaned_r = scan_and_clean(r, private_values)?;
        total_redacted += cleaned_r.redacted_count;
        header.push_str("- ");
        header.push_str(&cleaned_r.text);
        header.push('\n');
    }
    header.push_str("\n---\n\n");
    header.push_str(&cleaned_body.text);
    let sha256 = sha256_hex(header.as_bytes());
    Ok(CleanedText {
        text: header,
        sha256,
        redacted_count: total_redacted,
    })
}

/// Cleans and persists the next version of `(run_id, step_id)` into `blocks_v1_texts` as a whole
/// result (`is_only_a_part = false`).
pub fn save_cleaned_version(
    conn: &Connection,
    run_id: &str,
    step_id: &str,
    raw_text: &str,
    private_values: &[String],
    now: &str,
) -> Result<SavedTextVersion> {
    save_cleaned_version_with_part_flag(conn, run_id, step_id, raw_text, false, private_values, now)
}

/// Cleans and persists the next version of `(run_id, step_id)` into `blocks_v1_texts`, keeping the
/// `is_only_a_part` mark directly on the saved result itself so no card button (such as "Go on
/// without it" or "Work on it again") can strip it until that step produces a new whole result.
pub fn save_cleaned_version_with_part_flag(
    conn: &Connection,
    run_id: &str,
    step_id: &str,
    raw_text: &str,
    is_only_a_part: bool,
    private_values: &[String],
    now: &str,
) -> Result<SavedTextVersion> {
    let cleaned =
        scan_and_clean(raw_text, private_values).map_err(|e| WorkflowError::conflict(e.reason))?;
    let next_version: u32 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM blocks_v1_texts WHERE run_id = ?1 AND step_id = ?2",
            params![run_id, step_id],
            |r| r.get::<_, i64>(0),
        )?
        .try_into()
        .unwrap_or(1);
    conn.execute(
        "INSERT INTO blocks_v1_texts (
            run_id, step_id, version, text, sha256, is_only_a_part, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            run_id,
            step_id,
            i64::from(next_version),
            cleaned.text,
            cleaned.sha256,
            i64::from(is_only_a_part),
            now
        ],
    )?;
    Ok(SavedTextVersion {
        run_id: run_id.to_owned(),
        step_id: step_id.to_owned(),
        version: next_version,
        text: cleaned.text,
        sha256: cleaned.sha256,
        is_only_a_part,
        created_at: now.to_owned(),
    })
}

/// Loads the newest saved cleaned version of `(run_id, step_id)`.
pub fn latest_version(
    conn: &Connection,
    run_id: &str,
    step_id: &str,
) -> Result<Option<SavedTextVersion>> {
    conn.query_row(
        "SELECT version, text, sha256, is_only_a_part, created_at
         FROM blocks_v1_texts
         WHERE run_id = ?1 AND step_id = ?2
         ORDER BY version DESC
         LIMIT 1",
        params![run_id, step_id],
        |r| {
            let v: i64 = r.get(0)?;
            Ok(SavedTextVersion {
                run_id: run_id.to_owned(),
                step_id: step_id.to_owned(),
                version: u32::try_from(v).unwrap_or(0),
                text: r.get(1)?,
                sha256: r.get(2)?,
                is_only_a_part: r.get::<_, i64>(3)? != 0,
                created_at: r.get(4)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

/// Lists the newest saved version of EVERY step in `run_id`, oldest first (by `created_at ASC,
/// rowid ASC`), so a step without `reads` receives the newest result of every task and look that
/// ran before it across all blocks.
pub fn list_all_latest_versions_oldest_first(
    conn: &Connection,
    run_id: &str,
) -> Result<Vec<SavedTextVersion>> {
    let mut stmt = conn.prepare(
        "SELECT t.step_id, t.version, t.text, t.sha256, t.is_only_a_part, t.created_at
         FROM blocks_v1_texts t
         INNER JOIN (
             SELECT step_id, MAX(version) AS max_ver
             FROM blocks_v1_texts
             WHERE run_id = ?1
             GROUP BY step_id
         ) latest
         ON t.step_id = latest.step_id AND t.version = latest.max_ver
         WHERE t.run_id = ?1
         ORDER BY t.created_at ASC, t.rowid ASC",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| {
            let v: i64 = r.get(1)?;
            Ok(SavedTextVersion {
                run_id: run_id.to_owned(),
                step_id: r.get(0)?,
                version: u32::try_from(v).unwrap_or(0),
                text: r.get(2)?,
                sha256: r.get(3)?,
                is_only_a_part: r.get::<_, i64>(4)? != 0,
                created_at: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Lists every step of `run_id` whose newest saved result is marked `is_only_a_part == true`,
/// derived directly from saved results (never from open points) so cards and end reports always
/// name every partial result even after "Go on without it" or "Work on it again".
pub fn list_partial_steps(conn: &Connection, run_id: &str) -> Result<Vec<SavedTextVersion>> {
    let mut stmt = conn.prepare(
        "SELECT t.step_id, t.version, t.text, t.sha256, t.is_only_a_part, t.created_at
         FROM blocks_v1_texts t
         INNER JOIN (
             SELECT step_id, MAX(version) AS max_ver
             FROM blocks_v1_texts
             WHERE run_id = ?1
             GROUP BY step_id
         ) latest
         ON t.step_id = latest.step_id AND t.version = latest.max_ver
         WHERE t.run_id = ?1 AND t.is_only_a_part = 1
         ORDER BY t.step_id ASC",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| {
            let v: i64 = r.get(1)?;
            Ok(SavedTextVersion {
                run_id: run_id.to_owned(),
                step_id: r.get(0)?,
                version: u32::try_from(v).unwrap_or(0),
                text: r.get(2)?,
                sha256: r.get(3)?,
                is_only_a_part: r.get::<_, i64>(4)? != 0,
                created_at: r.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// THE SINGLE OUTBOUND CLEANING ENTRYPOINT for every surface (card, saved record, end report page,
/// wire message, log): recursively cleans BOTH object keys and string values using
/// [`scan_and_clean`].
///
/// If cleaning two distinct object keys produces the same cleaned key, disambiguates subsequent
/// keys (`"{clean} #2"`, `"{clean} #3"`, ...) so distinct entries never silently swallow one
/// another.
pub fn clean_json_value_everywhere(
    val: &serde_json::Value,
    private_values: &[String],
) -> Result<serde_json::Value> {
    match val {
        serde_json::Value::String(s) => Ok(serde_json::Value::String(
            scan_and_clean(s, private_values)
                .map_err(|e| WorkflowError::invalid(e.reason))?
                .text,
        )),
        serde_json::Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(clean_json_value_everywhere(item, private_values)?);
            }
            Ok(serde_json::Value::Array(out))
        }
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let clean_k = scan_and_clean(k, private_values)
                    .map_err(|e| WorkflowError::invalid(e.reason))?
                    .text;
                let final_k = if !out.contains_key(&clean_k) {
                    clean_k
                } else {
                    let mut chosen: Option<String> = None;
                    'outer: for sep in [" #", " ", "_", "-"] {
                        for suffix in 2usize..=1024 {
                            let candidate = format!("{clean_k}{sep}{suffix}");
                            let safe = scan_and_clean(&candidate, private_values)
                                .is_ok_and(|c| c.redacted_count == 0);
                            if safe && !out.contains_key(&candidate) {
                                chosen = Some(candidate);
                                break 'outer;
                            }
                        }
                    }
                    chosen.ok_or_else(|| {
                        WorkflowError::invalid(
                            "cannot disambiguate colliding cleaned key without reintroducing a private value",
                        )
                    })?
                };
                out.insert(final_k, clean_json_value_everywhere(v, private_values)?);
            }
            Ok(serde_json::Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

/// Looks up requested `sections` by their ORIGINAL (uncleaned) heading in `headings_in_work`,
/// then cleans BOTH the heading and the matched body for display/storage.
///
/// Returns a `Vec` preserving every requested section in deterministic list order; if two
/// distinct headings clean to the same text, subsequent occurrences receive `" (2)"`, `" (3)"`,
/// ... (without reintroducing any private value) so neither swallows the other and the original
/// uncleaned heading is never saved.
pub fn lookup_and_clean_sections(
    sections_requested: &[&str],
    headings_in_work: &[(String, String)],
    private_values: &[String],
) -> Result<Vec<(String, Option<String>)>> {
    let mut out = Vec::with_capacity(sections_requested.len());
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for &orig_heading in sections_requested {
        let matched_body = headings_in_work
            .iter()
            .find(|(h, _)| h == orig_heading)
            .map(|(_, body)| body.as_str());
        let base_heading = scan_and_clean(orig_heading, private_values)
            .map_err(|e| WorkflowError::invalid(e.reason))?
            .text;
        let clean_heading = if used_names.insert(base_heading.clone()) {
            base_heading
        } else {
            let mut n = 2usize;
            let mut chosen: Option<String> = None;
            for _ in 0..1024 {
                let candidate = format!("{base_heading} ({n})");
                if !used_names.contains(&candidate)
                    && scan_and_clean(&candidate, private_values)
                        .is_ok_and(|c| c.redacted_count == 0)
                {
                    used_names.insert(candidate.clone());
                    chosen = Some(candidate);
                    break;
                }
                n += 1;
            }
            chosen.unwrap_or_else(|| loop {
                let fallback = format!("{base_heading} {n}");
                if used_names.insert(fallback.clone()) {
                    return fallback;
                }
                n += 1;
            })
        };
        let clean_body = match matched_body {
            Some(body) => Some(
                scan_and_clean(body, private_values)
                    .map_err(|e| WorkflowError::invalid(e.reason))?
                    .text,
            ),
            None => None,
        };
        out.push((clean_heading, clean_body));
    }
    Ok(out)
}
