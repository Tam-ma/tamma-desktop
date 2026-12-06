//! Store A, the event store, is never deleted: it is the system's long-term memory
//! (`docs/architecture/EVENT-SOURCING-AND-WORKFLOWS.md`, "The event store is never deleted").
//!
//! The database refuses any update or delete of `dcb_events` / `dcb_event_tags` with triggers
//! (`history_is_append_only` in `event_store.rs`). These tests keep it that way: no migration and
//! no production code may drop those triggers, drop, alter, rename or rebuild those tables, or
//! delete from them; and after every migration has run, the four triggers exist.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod source_scan;

use regex::Regex;
use rusqlite::Connection;

/// Statements that would remove history or the guard that protects it.
const FORBIDDEN: &[(&str, &str)] = &[
    (
        r"(?i)\bdrop\s+trigger\s+(if\s+exists\s+)?[`\x22]?dcb_",
        "drops a dcb_ trigger",
    ),
    (
        r"(?i)\bdrop\s+table\s+(if\s+exists\s+)?[`\x22]?dcb_event",
        "drops an event table",
    ),
    (
        r"(?i)\balter\s+table\s+[`\x22]?dcb_event",
        "alters an event table",
    ),
    (
        r"(?i)\brename\s+to\s+[`\x22]?dcb_event",
        "renames a table over an event table",
    ),
    (r"(?i)\bdelete\s+from\s+[`\x22]?dcb_event", "deletes events"),
    (r"(?i)\bupdate\s+[`\x22]?dcb_event", "rewrites events"),
    (
        r"(?i)\bcreate\s+table\s+(if\s+not\s+exists\s+)?[`\x22]?dcb_events?_(new|old|tmp|copy)",
        "rebuilds an event table",
    ),
    (
        r"(?i)\binsert\s+into\s+[`\x22]?dcb_event[a-z_]*[`\x22]?\s*(\([^)]*\)\s*)?select\b",
        "copies events between tables",
    ),
];

#[test]
fn no_migration_or_production_code_removes_history() {
    let root = source_scan::repo_root();
    let mut files = Vec::new();
    for dir in source_scan::ROOTS {
        source_scan::production_sources(&root.join(dir), &mut files);
    }
    assert!(
        files.iter().any(|f| f.ends_with("0001_dcb_events.sql")),
        "the migrations were scanned"
    );
    let rules: Vec<(Regex, &str)> = FORBIDDEN
        .iter()
        .map(|(re, why)| (Regex::new(re).unwrap(), *why))
        .collect();
    let mut found = Vec::new();
    for file in &files {
        // This file names the statements it forbids.
        if file.ends_with("event_store_forever.rs") {
            continue;
        }
        let text = std::fs::read_to_string(file).unwrap_or_default();
        // A file's own unit tests may exercise the guard; its production code may not.
        let text = source_scan::production_lines(&text).join("\n");
        for (re, why) in &rules {
            if let Some(m) = re.find(&text) {
                found.push(format!("{} {why}: `{}`", file.display(), m.as_str()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "history must never be removed:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_guard_finds_each_forbidden_statement() {
    let samples = [
        "DROP TRIGGER dcb_events_immutable_delete",
        "drop table if exists dcb_event_tags",
        "ALTER TABLE dcb_events ADD COLUMN x",
        "ALTER TABLE t RENAME TO dcb_events",
        "DELETE FROM dcb_events WHERE seq < 10",
        "UPDATE dcb_event_tags SET tag_value = ''",
        "CREATE TABLE dcb_events_new (seq INTEGER)",
        "INSERT INTO dcb_events SELECT * FROM old",
    ];
    for (sample, (re, why)) in samples.iter().zip(FORBIDDEN) {
        assert!(Regex::new(re).unwrap().is_match(sample), "{why}: {sample}");
    }
    assert!(!Regex::new(FORBIDDEN[4].0)
        .unwrap()
        .is_match("DELETE FROM blobs WHERE expendable = 1"));
}

#[test]
fn after_every_migration_the_four_immutability_triggers_exist() {
    let fx = common::Fixture::new();
    let store = fx.open();
    store.shutdown();
    let conn = Connection::open(fx.db()).unwrap();
    let mut stmt = conn
        .prepare("SELECT name, tbl_name FROM sqlite_master WHERE type = 'trigger' ORDER BY name")
        .unwrap();
    let triggers: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for (name, table) in [
        ("dcb_event_tags_immutable_delete", "dcb_event_tags"),
        ("dcb_event_tags_immutable_update", "dcb_event_tags"),
        ("dcb_events_immutable_delete", "dcb_events"),
        ("dcb_events_immutable_update", "dcb_events"),
    ] {
        assert!(
            triggers.contains(&(name.to_owned(), table.to_owned())),
            "{name} missing: {triggers:?}"
        );
    }
    let migrations: i64 = conn
        .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
        .unwrap();
    assert!(migrations >= 4, "every migration ran ({migrations})");
}
