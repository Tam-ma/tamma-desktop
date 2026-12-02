//! Antigravity use outside Tamma, for the Usage screen.
//!
//! Reads `agy`'s own conversation databases on this computer (see
//! [`tamma_agy_usage`]) when the person has turned on "Include Antigravity
//! use outside Tamma". Local display only: the rows go to this window and nowhere else, and
//! nothing is stored. Only the fixed folders under the home folder are read (no override
//! variable is honoured). Tamma's own Antigravity turns are already on the screen from their turn
//! records: every `antigravity-acp` folder (where Tamma's sessions live) and Tamma's own state
//! folder are skipped, so nothing is counted twice. If `agy` changes its format the answer is
//! simply empty.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Serialize;
use tamma_agy_usage::{history_roots, AntigravityUsageReader, AntigravityUsageRecord, Scan};

use crate::ipc::CommandError;

/// Rows returned per call, newest kept.
const MAX_ROWS: usize = 20_000;
/// The furthest back the Usage screen looks (its longest range is 90 days).
const MAX_LOOKBACK_MS: i64 = 92 * 24 * 3_600_000;

/// One model call, shaped like the Usage screen's `UsageRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutsideUsageRow {
    pub id: String,
    pub at: i64,
    pub provider: &'static str,
    pub account: &'static str,
    pub environment: &'static str,
    pub model: String,
    pub input: u64,
    /// Output including thinking, as the screen counts it.
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub speed: &'static str,
    pub session: String,
}

/// What one call read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutsideUsage {
    /// Oldest first.
    pub rows: Vec<OutsideUsageRow>,
    /// `false` when some files were left for later (too many, or out of time): asking again
    /// carries on from what is already read.
    pub complete: bool,
    /// `true` when there were more calls than this answer carries: only the newest are here.
    pub trimmed: bool,
}

/// Shared by every call; it locks its cache only briefly, never while a database is read.
fn reader() -> &'static AntigravityUsageReader {
    static READER: OnceLock<AntigravityUsageReader> = OnceLock::new();
    READER.get_or_init(AntigravityUsageReader::new)
}

fn row(r: AntigravityUsageRecord) -> OutsideUsageRow {
    OutsideUsageRow {
        id: format!("antigravity-outside:{}", r.id),
        at: r.at_ms,
        provider: "antigravity",
        account: "Outside Tamma",
        environment: "local",
        model: r.model,
        input: r.input,
        output: r.output.saturating_add(r.reasoning),
        cache_read: r.cache_read,
        cache_write: r.cache_write,
        speed: "standard",
        session: r.session,
    }
}

/// Reads the rows since `since_ms` from the folders `env` points at.
pub fn rows_since(env: &[(String, String)], since_ms: i64, now_ms: i64) -> OutsideUsage {
    let get = |key: &str| {
        env.iter()
            .rev()
            .find(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty())
            .map(|(_, v)| v.as_str())
    };
    let Some(home) = get(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(Path::new)
        .filter(|h| h.is_absolute())
    else {
        return OutsideUsage {
            rows: Vec::new(),
            complete: true,
            trimmed: false,
        };
    };
    let roots = history_roots(home);
    // Tamma's own state folder (account profiles live there): `TAMMA_HOME`, else `~/.tamma`.
    let state: PathBuf = get(tamma_core::paths::TAMMA_HOME_ENV)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".tamma"));
    let since = since_ms.max(now_ms.saturating_sub(MAX_LOOKBACK_MS));
    let scan = reader().scan(&roots, &[state], since);
    answer(scan, MAX_ROWS)
}

/// The newest `max_rows` calls of `scan`, saying whether any were left out.
fn answer(scan: Scan, max_rows: usize) -> OutsideUsage {
    let skip = scan.records.len().saturating_sub(max_rows);
    OutsideUsage {
        rows: scan.records.into_iter().skip(skip).map(row).collect(),
        complete: scan.complete,
        trimmed: skip > 0,
    }
}

/// `antigravity_usage_outside`: Antigravity use from outside Tamma since `since_ms`. Called only
/// after the person turns it on.
#[tauri::command]
pub async fn antigravity_usage_outside(since_ms: i64) -> Result<OutsideUsage, CommandError> {
    let env = crate::account_env::launch_env();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    tokio::task::spawn_blocking(move || rows_since(&env, since_ms, now))
        .await
        .map_err(|_| CommandError {
            code: "USAGE.READ_FAILED".into(),
            message: "Antigravity usage could not be read".into(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_there_is_an_empty_answer() {
        let home = tempfile::tempdir().unwrap();
        let env = vec![(
            "HOME".to_owned(),
            home.path().to_string_lossy().into_owned(),
        )];
        let empty = OutsideUsage {
            rows: Vec::new(),
            complete: true,
            trimmed: false,
        };
        assert_eq!(rows_since(&env, 0, 1_800_000_000_000), empty);
        assert_eq!(rows_since(&[], 0, 1_800_000_000_000), empty);
        assert_eq!(
            serde_json::to_value(&empty).unwrap(),
            serde_json::json!({ "rows": [], "complete": true, "trimmed": false })
        );
    }

    fn record(id: &str, at_ms: i64) -> AntigravityUsageRecord {
        AntigravityUsageRecord {
            id: id.into(),
            session: "conv".into(),
            at_ms,
            model: "gemini-3.1-pro".into(),
            input: 1,
            output: 1,
            reasoning: 0,
            cache_read: 0,
            cache_write: 0,
        }
    }

    #[test]
    fn too_many_calls_keeps_the_newest_and_says_so() {
        let scan = |complete| Scan {
            records: vec![record("a", 1), record("b", 2), record("c", 3)],
            complete,
        };
        let got = answer(scan(true), 2);
        let ids: Vec<&str> = got.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["antigravity-outside:b", "antigravity-outside:c"]);
        assert!(got.trimmed);
        assert!(
            got.complete,
            "every file was read; only the answer is shorter"
        );
        let all = answer(scan(false), 3);
        assert_eq!(
            (all.rows.len(), all.trimmed, all.complete),
            (3, false, false)
        );
    }

    #[test]
    fn rows_match_the_usage_screen_and_count_thinking_as_output() {
        let r = row(AntigravityUsageRecord {
            id: "agy:r-1".into(),
            session: "conv".into(),
            at_ms: 42,
            model: "gemini-3.1-pro".into(),
            input: 10,
            output: 4,
            reasoning: 2,
            cache_read: 100,
            cache_write: 0,
        });
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "id": "antigravity-outside:agy:r-1", "at": 42, "provider": "antigravity",
                "account": "Outside Tamma", "environment": "local", "model": "gemini-3.1-pro",
                "input": 10, "output": 6, "cacheRead": 100, "cacheWrite": 0,
                "speed": "standard", "session": "conv",
            })
        );
    }
}
