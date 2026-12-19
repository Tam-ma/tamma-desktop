//! Token usage of Tamma's own Antigravity turns, from the ACP session's conversation database
//! (`agy` reports none over ACP). The reading itself is [`tamma_agy_usage`]: read-only, never
//! through a link, and quiet when the format is not what it expects.

use std::collections::HashSet;
use std::path::Path;

use tamma_agy_usage::{conversation_calls, Unread};

use crate::driver::{TokenUsage, UsageReported};
use crate::drivers::antigravity_errors::SessionLog;
use crate::session_usage::LoggedUsage;

/// The calls already in a session's log before a turn (their response and row ids).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnBaseline(HashSet<String>);

/// Takes the baseline before a turn, from the session's log in `conversations` (the folder
/// [`crate::drivers::antigravity_layout::conversations_dir`] gives): empty when the session has no log yet, or a log that is a
/// database without `agy`'s tables yet; `None` when the log is there but cannot be read (a link,
/// too large, not a database, or locked right now). The turn's usage is then left unfilled rather
/// than risk counting earlier calls again.
pub fn session_baseline(conversations: &Path, session_id: &str) -> Option<TurnBaseline> {
    let log = SessionLog::locate(conversations, session_id)?;
    if !log.exists() {
        return Some(TurnBaseline::default());
    }
    match conversation_calls(log.checked_path()?) {
        Ok(calls) => Some(TurnBaseline(
            calls.into_iter().flat_map(|c| c.ids).collect(),
        )),
        Err(Unread::NotConversation | Unread::Busy) => None,
    }
}

/// This turn's usage: the calls in the session's log that were not there in `before`.
pub fn session_turn_usage(
    conversations: &Path,
    session_id: &str,
    before: &TurnBaseline,
) -> Option<LoggedUsage> {
    let log = SessionLog::locate(conversations, session_id)?;
    let calls = conversation_calls(log.checked_path()?).ok()?;
    let mut out = LoggedUsage {
        usage: TokenUsage::default(),
        reported: UsageReported::all(),
        model: None,
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        records: 0,
    };
    let mut models = crate::driver::TurnModelTracker::default();
    // Each call appears once already, even when both of `agy`'s tables record it.
    for c in calls
        .into_iter()
        .filter(|c| !c.ids.iter().any(|id| before.0.contains(id)))
    {
        let call_usage = TokenUsage {
            input_tokens: c.input,
            output_tokens: c.output,
            reasoning_tokens: c.reasoning,
            cached_input_tokens: c.cache_read,
            cache_write_input_tokens: c.cache_write,
        };
        let u = &mut out.usage;
        u.input_tokens = u.input_tokens.saturating_add(c.input);
        u.output_tokens = u.output_tokens.saturating_add(c.output);
        u.reasoning_tokens = u.reasoning_tokens.saturating_add(c.reasoning);
        u.cached_input_tokens = u.cached_input_tokens.saturating_add(c.cache_read);
        u.cache_write_input_tokens = u.cache_write_input_tokens.saturating_add(c.cache_write);
        models.observe(c.model.as_deref());
        if let Some(m) = c.model.as_deref() {
            crate::driver::merge_model_usage(
                &mut out.model_usage,
                m,
                call_usage,
                Some(UsageReported::all()),
            );
        }
        out.records += 1;
    }
    out.model_usage.sort_by(|a, b| a.model.cmp(&b.model));
    let (primary, aux) = models.finish();
    out.model = primary;
    out.aux_models = aux;
    (out.records > 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tamma_agy_usage::fixture::*;

    /// Whole seconds, as `agy` stamps them.
    const T: i64 = 1_800_000_000_000;

    struct Log {
        _home: tempfile::TempDir,
        dir: std::path::PathBuf,
        db: rusqlite::Connection,
    }

    impl Log {
        fn new() -> Log {
            let home = tempfile::tempdir().unwrap();
            let dir = home.path().join("antigravity-acp/conversations");
            std::fs::create_dir_all(&dir).unwrap();
            let db = rusqlite::Connection::open(dir.join("s-1.db")).unwrap();
            db.execute_batch(SCHEMA).unwrap();
            Log {
                dir,
                _home: home,
                db,
            }
        }

        fn put(&self, table: &str, col: &str, idx: i64, blob: Vec<u8>) {
            self.db
                .execute(
                    &format!("INSERT INTO {table} (idx, {col}) VALUES (?1, ?2)"),
                    rusqlite::params![idx, blob],
                )
                .unwrap();
        }

        fn baseline(&self) -> TurnBaseline {
            session_baseline(&self.dir, "s-1").unwrap()
        }

        fn turn(&self, before: &TurnBaseline) -> Option<LoggedUsage> {
            session_turn_usage(&self.dir, "s-1", before)
        }
    }

    #[test]
    fn a_turn_counts_exactly_the_calls_it_added() {
        let log = Log::new();
        log.put(
            "steps",
            "metadata",
            1,
            step(1016, "Gemini 3.1 Pro", T, usage(1016, 50, 5, 0, 0, "old")),
        );
        let before = log.baseline();
        // Stamped in the same second the turn started, and recorded in both tables.
        log.put(
            "steps",
            "metadata",
            2,
            step(1016, "", T, usage(1016, 10, 4, 20, 1, "new")),
        );
        log.put(
            "gen_metadata",
            "data",
            2,
            generation(1016, "", T, usage(1016, 10, 4, 20, 1, "new")),
        );
        let got = log.turn(&before).unwrap();
        assert_eq!(got.records, 1);
        assert_eq!(got.usage.input_tokens, 10);
        assert_eq!(got.usage.output_tokens, 3);
        assert_eq!(got.usage.reasoning_tokens, 1);
        assert_eq!(got.usage.cached_input_tokens, 20);
        assert_eq!(got.model.as_deref(), Some("gemini-3.1-pro"));

        // The next turn, back to back in the same second, counts only its own call.
        let before = log.baseline();
        assert!(log.turn(&before).is_none(), "nothing new yet");
        log.put(
            "steps",
            "metadata",
            3,
            step(1016, "", T, usage(0, 7, 2, 0, 0, "")),
        );
        let got = log.turn(&before).unwrap();
        assert_eq!((got.records, got.usage.input_tokens), (1, 7));
    }

    #[test]
    fn a_session_with_no_log_yet_starts_empty_and_bad_ids_are_refused() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("antigravity-cli/conversations");
        assert_eq!(
            session_baseline(&dir, "s-new"),
            Some(TurnBaseline::default())
        );
        assert!(session_turn_usage(&dir, "s-new", &TurnBaseline::default()).is_none());
        assert!(session_baseline(&dir, "../s-1").is_none());
    }

    #[test]
    fn a_log_without_tables_yet_starts_empty_but_an_unreadable_one_gives_no_baseline() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("antigravity-acp/conversations");
        std::fs::create_dir_all(&dir).unwrap();
        // Just created by `agy`: a database with none of its tables yet.
        rusqlite::Connection::open(dir.join("fresh.db"))
            .unwrap()
            .execute_batch("PRAGMA user_version = 1;")
            .unwrap();
        assert_eq!(
            session_baseline(&dir, "fresh"),
            Some(TurnBaseline::default())
        );
        // Not a database at all.
        std::fs::write(dir.join("junk.db"), b"not a database").unwrap();
        assert_eq!(session_baseline(&dir, "junk"), None);
        // A log whose WAL is too large.
        let big = Log::new();
        std::fs::File::create(big.dir.join("s-1.db-wal"))
            .unwrap()
            .set_len((256 << 20) + 1)
            .unwrap();
        assert_eq!(session_baseline(&big.dir, "s-1"), None);
        // A log that is a link.
        #[cfg(unix)]
        {
            let elsewhere = tempfile::tempdir().unwrap();
            let target = elsewhere.path().join("real.db");
            rusqlite::Connection::open(&target)
                .unwrap()
                .execute_batch(SCHEMA)
                .unwrap();
            std::os::unix::fs::symlink(&target, dir.join("linked.db")).unwrap();
            assert_eq!(session_baseline(&dir, "linked"), None);
        }
    }

    #[test]
    fn mixed_models_keep_primary_and_collect_aux_models_and_missing_stays_none() {
        let log = Log::new();
        let before = log.baseline();
        log.put(
            "steps",
            "metadata",
            1,
            step(1016, "Gemini 3.1 Pro", T, usage(1016, 100, 20, 0, 0, "c1")),
        );
        log.put(
            "steps",
            "metadata",
            2,
            step(
                1017,
                "Gemini 3 Flash",
                T,
                usage(1017, 5000, 1000, 0, 0, "c2"),
            ),
        );
        let got = log.turn(&before).unwrap();
        assert_eq!(got.model.as_deref(), Some("gemini-3.1-pro"));
        assert_eq!(got.aux_models, vec!["gemini-3-flash".to_owned()]);

        let log_missing = Log::new();
        let before_missing = log_missing.baseline();
        log_missing.put(
            "steps",
            "metadata",
            1,
            step(0, "", T, usage(0, 10, 2, 0, 0, "m1")),
        );
        let got = log_missing.turn(&before_missing).unwrap();
        assert_eq!(got.model, None);
        assert!(got.aux_models.is_empty());
    }
}
