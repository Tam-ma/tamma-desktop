//! Token usage of Tamma's own Antigravity turns, from the ACP session's conversation database
//! (`agy` reports none over ACP). The reading itself is [`tamma_agy_usage`]: read-only, never
//! through a link, and quiet when the format is not what it expects.

use std::path::Path;

use crate::driver::{TokenUsage, UsageReported};
use crate::session_usage::LoggedUsage;

/// This turn's usage: calls with their own time at or after `since_ms`.
pub fn session_turn_usage(
    gemini_home: &Path,
    session_id: &str,
    since_ms: i64,
) -> Option<LoggedUsage> {
    let log = crate::drivers::antigravity_errors::SessionLog::locate(gemini_home, session_id)?;
    let calls = tamma_agy_usage::conversation_calls(log.checked_path()?)?;
    let mut out = LoggedUsage {
        usage: TokenUsage::default(),
        reported: UsageReported::all(),
        model: None,
        records: 0,
    };
    // Each call appears once already, even when both of `agy`'s tables record it.
    for c in calls
        .into_iter()
        .filter(|c| c.at_ms.is_some_and(|t| t >= since_ms))
    {
        let u = &mut out.usage;
        u.input_tokens = u.input_tokens.saturating_add(c.input);
        u.output_tokens = u.output_tokens.saturating_add(c.output);
        u.reasoning_tokens = u.reasoning_tokens.saturating_add(c.reasoning);
        u.cached_input_tokens = u.cached_input_tokens.saturating_add(c.cache_read);
        u.cache_write_input_tokens = u.cache_write_input_tokens.saturating_add(c.cache_write);
        if c.model.is_some() {
            out.model = c.model;
        }
        out.records += 1;
    }
    (out.records > 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tamma_agy_usage::fixture::*;

    const T: i64 = 1_800_000_000_000;

    #[test]
    fn a_turn_counts_only_its_own_calls() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("antigravity-acp/conversations");
        std::fs::create_dir_all(&dir).unwrap();
        let c = rusqlite::Connection::open(dir.join("s-1.db")).unwrap();
        c.execute_batch(SCHEMA).unwrap();
        let put = |table: &str, col: &str, idx: i64, blob: Vec<u8>| {
            c.execute(
                &format!("INSERT INTO {table} (idx, {col}) VALUES (?1, ?2)"),
                rusqlite::params![idx, blob],
            )
            .unwrap();
        };
        put(
            "steps",
            "metadata",
            1,
            step(
                1016,
                "Gemini 3.1 Pro",
                T - 5_000,
                usage(1016, 50, 5, 0, 0, "old"),
            ),
        );
        put(
            "steps",
            "metadata",
            2,
            step(1016, "", T + 1_000, usage(1016, 10, 4, 20, 1, "new")),
        );
        put(
            "gen_metadata",
            "data",
            2,
            generation(1016, "", T + 1_000, usage(1016, 10, 4, 20, 1, "new")),
        );
        let got = session_turn_usage(home.path(), "s-1", T).unwrap();
        assert_eq!(got.records, 1);
        assert_eq!(got.usage.input_tokens, 10);
        assert_eq!(got.usage.output_tokens, 3);
        assert_eq!(got.usage.reasoning_tokens, 1);
        assert_eq!(got.usage.cached_input_tokens, 20);
        assert_eq!(got.model.as_deref(), Some("gemini-3.1-pro"));
        assert!(session_turn_usage(home.path(), "s-1", T + 10_000).is_none());
        assert!(session_turn_usage(home.path(), "../s-1", 0).is_none());
    }
}
