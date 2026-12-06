//! Store A, the event store, is never deleted: it is the system's long-term memory
//! (`docs/architecture/EVENT-SOURCING-AND-WORKFLOWS.md`, "The event store is never deleted").
//!
//! Three layers keep it that way:
//! - **Who may name the tables.** Only the files in [`MAY_NAME_THE_EVENT_TABLES`] (the store's own
//!   append, query and migration code) may mention `dcb_event…` or build a name from `"dcb"`.
//!   Any other production file that does fails, however the statement is spelled.
//! - **What those files may say.** Their SQL, with comments, quotes, brackets and schema prefixes
//!   removed, may not drop the triggers, alter, rename, drop or rebuild the tables, delete from
//!   or update them, replace rows, or copy them; and no production file may make the schema
//!   writable.
//! - **What the database refuses.** At run time, updates and deletes of both tables fail, and the
//!   six triggers (no update, no delete, no replacing insert, on each table) exist after every
//!   migration has run.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod source_scan;

use regex::Regex;
use rusqlite::Connection;

/// The only production files that may name the event tables.
const MAY_NAME_THE_EVENT_TABLES: &[&str] = &[
    "crates/tamma-store/src/append.rs",
    "crates/tamma-store/src/lib.rs",
    "crates/tamma-store/src/migrations.rs",
    "crates/tamma-store/src/migrations/0001_dcb_events.sql",
    "crates/tamma-store/src/migrations/0002_projections.sql",
    "crates/tamma-store/src/migrations/0005_dcb_events_no_replace.sql",
    "crates/tamma-store/src/query.rs",
    "crates/tamma-store/src/store.rs",
];

/// A mention of the event tables, or a table name being built from its prefix.
const NAMES_THE_TABLES: &str = r#"(?i)dcb_event|"dcb[^a-z0-9]"#;

/// Statements that would remove history or the guard that protects it, matched against
/// [`normalized`] SQL.
const FORBIDDEN: &[(&str, &str)] = &[
    (r"\bdrop trigger (if exists )?dcb_", "drops a dcb_ trigger"),
    (
        r"\bdrop table (if exists )?dcb_event",
        "drops an event table",
    ),
    (r"\balter table dcb_event", "alters an event table"),
    (
        r"\brename to dcb_event",
        "renames a table over an event table",
    ),
    (r"\bdelete from dcb_event", "deletes events"),
    (r"\bupdate (or [a-z]+ )?dcb_event", "rewrites events"),
    (
        r"\binsert or (replace|ignore|abort|fail|rollback) into dcb_event",
        "replaces events",
    ),
    (r"\breplace into dcb_event", "replaces events"),
    (
        r"\bcreate table (if not exists )?dcb_events?_(new|old|tmp|copy)",
        "rebuilds an event table",
    ),
    (
        r"\binsert into dcb_event[a-z_]* (\([^)]*\) )?select\b",
        "copies events between tables",
    ),
];

/// Statements no production file may contain at all.
const FORBIDDEN_ANYWHERE: &[(&str, &str)] = &[
    (r"\bpragma writable_schema\b", "makes the schema writable"),
    (r"\bupdate sqlite_(master|schema)\b", "rewrites the schema"),
    (
        r"\bpragma recursive_triggers ?= ?(0|off|false|no)\b",
        "turns triggers off",
    ),
];

/// SQL text with what could hide a statement removed: comments, quotes, brackets and backticks,
/// `main.` / `temp.` schema prefixes, and runs of whitespace; lower case.
fn normalized(text: &str) -> String {
    let block = Regex::new(r"(?s)/\*.*?\*/").unwrap();
    let line = Regex::new(r"--[^\n]*").unwrap();
    let text = block.replace_all(text, " ");
    let text = line.replace_all(&text, " ");
    let text: String = text
        .chars()
        .map(|c| {
            if matches!(c, '"' | '\'' | '`' | '[' | ']') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let schema = Regex::new(r"(?i)\b(main|temp)\s*\.\s*").unwrap();
    let text = schema.replace_all(&text, "");
    let space = Regex::new(r"\s+").unwrap();
    space.replace_all(&text, " ").to_lowercase()
}

fn production_files() -> Vec<(String, String)> {
    let root = source_scan::repo_root();
    let mut files = Vec::new();
    for dir in source_scan::ROOTS {
        source_scan::production_sources(&root.join(dir), &mut files);
    }
    assert!(
        files.iter().any(|f| f.ends_with("0001_dcb_events.sql")),
        "the migrations were scanned"
    );
    files
        .iter()
        .map(|f| {
            let rel = f
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(f).unwrap_or_default();
            // A file's own unit tests may exercise the guard; its production code may not.
            (rel, source_scan::production_lines(&text).join("\n"))
        })
        .collect()
}

/// Every violation in `files`: `(path, why)`.
fn violations(files: &[(String, String)]) -> Vec<String> {
    let names = Regex::new(NAMES_THE_TABLES).unwrap();
    let rules = |list: &[(&str, &'static str)]| -> Vec<(Regex, &'static str)> {
        list.iter()
            .map(|(re, why)| (Regex::new(re).unwrap(), *why))
            .collect()
    };
    let (forbidden, anywhere) = (rules(FORBIDDEN), rules(FORBIDDEN_ANYWHERE));
    let mut found = Vec::new();
    for (path, text) in files {
        let sql = normalized(text);
        for (re, why) in &anywhere {
            if re.is_match(&sql) {
                found.push(format!("{path} {why}"));
            }
        }
        if !MAY_NAME_THE_EVENT_TABLES.contains(&path.as_str()) {
            if let Some(m) = names.find(text) {
                found.push(format!(
                    "{path} names the event tables (`{}`): only the store's own files may",
                    m.as_str()
                ));
            }
            continue;
        }
        for (re, why) in &forbidden {
            if let Some(m) = re.find(&sql) {
                found.push(format!("{path} {why}: `{}`", m.as_str()));
            }
        }
    }
    found
}

#[test]
fn only_the_store_names_the_event_tables_and_it_never_removes_history() {
    let files = production_files();
    for allowed in MAY_NAME_THE_EVENT_TABLES {
        assert!(
            files.iter().any(|(p, _)| p == allowed),
            "{allowed} is gone: update the allowlist"
        );
    }
    let found = violations(&files);
    assert!(
        found.is_empty(),
        "history must never be removed:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_guard_finds_each_forbidden_statement_however_it_is_spelled() {
    let store = "crates/tamma-store/src/store.rs";
    let samples = [
        "DROP TRIGGER dcb_events_immutable_delete",
        "drop table if exists dcb_event_tags",
        "ALTER TABLE dcb_events ADD COLUMN x",
        "ALTER TABLE t RENAME TO dcb_events",
        "DELETE FROM dcb_events WHERE seq < 10",
        "DELETE FROM main.dcb_events",
        "DELETE FROM [dcb_events]",
        "DELETE /* hidden */ FROM \"dcb_events\"",
        "DELETE -- hidden\n FROM `dcb_event_tags`",
        "UPDATE dcb_event_tags SET tag_value = ''",
        "UPDATE OR REPLACE dcb_events SET payload = '{}'",
        "INSERT OR REPLACE INTO dcb_events (seq) VALUES (1)",
        "REPLACE INTO dcb_event_tags VALUES (1, 'a', 'b')",
        "CREATE TABLE dcb_events_new (seq INTEGER)",
        "INSERT INTO dcb_events SELECT * FROM old",
        "PRAGMA writable_schema = 1",
        "PRAGMA recursive_triggers = OFF",
    ];
    for sample in samples {
        let found = violations(&[(store.to_owned(), sample.to_owned())]);
        assert!(!found.is_empty(), "{sample} was not caught");
    }
    // Outside the store, naming the tables at all is refused, even built at run time.
    for sample in [
        "conn.execute(\"SELECT 1 FROM dcb_events\", [])",
        "format!(\"DELETE FROM {}_events\", \"dcb\")",
    ] {
        let found = violations(&[("crates/tammad/src/x.rs".to_owned(), sample.to_owned())]);
        assert_eq!(found.len(), 1, "{sample}: {found:?}");
    }
    // What the store may do: append and read; and other tables are other tables.
    for ok in [
        "INSERT INTO dcb_events (event_id, event_type) VALUES (?1, ?2)",
        "SELECT MAX(seq) FROM dcb_events",
        "DELETE FROM blobs WHERE expendable = 1",
    ] {
        assert!(
            violations(&[(store.to_owned(), ok.to_owned())]).is_empty(),
            "{ok}"
        );
    }
}

#[test]
fn the_database_refuses_to_change_or_remove_an_event() {
    let fx = common::Fixture::new();
    let store = fx.open();
    common::append_one(
        &store,
        common::ev(
            "TEST.EVENT.RECORDED",
            serde_json::json!({"n": 1}),
            &[("k", "v")],
        ),
    );
    store.shutdown();
    let conn = Connection::open(fx.db()).unwrap();
    let before: i64 = conn
        .query_row("SELECT count(*) FROM dcb_events", [], |r| r.get(0))
        .unwrap();
    assert!(before > 0);
    for statement in [
        "UPDATE dcb_events SET payload = '{}'",
        "DELETE FROM dcb_events",
        "UPDATE dcb_event_tags SET tag_value = 'x'",
        "DELETE FROM dcb_event_tags",
    ] {
        assert!(
            conn.execute(statement, []).is_err(),
            "{statement} was allowed"
        );
    }
    // Replacing a committed row deletes it without firing DELETE triggers; 0005's triggers
    // refuse the insert itself.
    for statement in [
        "INSERT OR REPLACE INTO dcb_events SELECT * FROM dcb_events",
        "REPLACE INTO dcb_event_tags SELECT * FROM dcb_event_tags",
    ] {
        let refused = conn.execute(statement, []).unwrap_err().to_string();
        assert!(refused.contains("append-only"), "{statement}: {refused}");
    }
    let after: i64 = conn
        .query_row("SELECT count(*) FROM dcb_events", [], |r| r.get(0))
        .unwrap();
    assert_eq!(before, after);
}

#[test]
fn after_every_migration_the_six_immutability_triggers_exist() {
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
        ("dcb_event_tags_no_replace", "dcb_event_tags"),
        ("dcb_events_no_replace", "dcb_events"),
    ] {
        assert!(
            triggers.contains(&(name.to_owned(), table.to_owned())),
            "{name} missing: {triggers:?}"
        );
    }
    let migrations: i64 = conn
        .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
        .unwrap();
    assert!(migrations >= 5, "every migration ran ({migrations})");
}
