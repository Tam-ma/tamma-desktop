//! Schema 2 (docs/design/ORCHESTRATOR-PER-PROJECT.md §12.2): a schema-1 database with one
//! daemon-wide Tamma agent opens cleanly; every project it knows gets its own agent, every
//! message keeps its project, id and sequence, and the old totals are recorded, not reassigned.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;

const SCHEMA_1: &str = include_str!("fixtures/workflows-schema1.sql");

fn db_path(h: &Harness) -> std::path::PathBuf {
    h.base
        .join("state")
        .join("workflows")
        .join("workflows.sqlite")
}

/// Writes the schema-1 fixture the way 0.1.11 left it: WAL mode, with the rows still in the
/// write-ahead log (no checkpoint). Keep the returned connection open while migrating so the
/// log is not folded back into the main file first.
fn seed(h: &Harness, extra: &str) -> rusqlite::Connection {
    std::fs::create_dir_all(db_path(h).parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(db_path(h)).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    conn.execute_batch(SCHEMA_1).unwrap();
    conn.execute_batch(extra).unwrap();
    conn
}

fn count(path: &std::path::Path, table: &str) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn backups(h: &Harness) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(db_path(h).parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".bak-"))
        .collect();
    names.sort();
    names
}

fn messages(h: &Harness) -> Vec<(i64, String, String)> {
    let conn = rusqlite::Connection::open(db_path(h)).unwrap();
    let mut stmt = conn
        .prepare("SELECT seq, message_id, project_id FROM orc_messages ORDER BY seq")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn schema_1_singleton_splits_into_one_agent_per_known_project() {
    let h = Harness::new();
    let _wal = seed(&h, "");
    let wal = db_path(&h).with_extension("sqlite-wal");
    assert!(
        wal.metadata().unwrap().len() > 0,
        "fixture rows live in the WAL"
    );
    let before = messages(&h);
    let wf = h.open();

    // Gate history, tasks and the outbox are untouched; the old principal still parses.
    for (table, n) in [("bookmarks", 2), ("tasks", 1), ("outbox", 2)] {
        assert_eq!(count(&db_path(&h), table), n, "{table}");
    }
    let consumed_by: String = rusqlite::Connection::open(db_path(&h))
        .unwrap()
        .query_row(
            "SELECT consumed_by FROM bookmarks WHERE bookmark_id = 'bm-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let legacy = tamma_workflows::orc::parse_principal(&consumed_by).unwrap();
    assert_eq!(
        (legacy.project_id, legacy.orc_id.as_str()),
        (None, "orc-legacy0001")
    );

    // One WAL-safe backup of the schema-1 file, holding the singleton as it was.
    assert_eq!(backups(&h), ["workflows.sqlite.bak-1"]);
    let backup = tamma_workflows::db::backup_path(&db_path(&h), 1);
    assert_eq!(count(&backup, "orc_messages"), 5);
    assert_eq!(count(&backup, "bookmarks"), 2);
    let legacy_id: String = rusqlite::Connection::open(&backup)
        .unwrap()
        .query_row("SELECT orc_id FROM orc_state WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(legacy_id, "orc-legacy0001");

    let all = wf.orc_status(json!({})).unwrap();
    let projects: Vec<_> = all["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["project_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(projects, ["default", "farm", "shop"]);
    let mut ids = std::collections::BTreeSet::new();
    for p in all["projects"].as_array().unwrap() {
        let id = p["orc_id"].as_str().unwrap();
        assert_ne!(id, "orc-legacy0001", "the singleton id is not reused");
        assert!(ids.insert(id.to_owned()), "agent ids are unique");
        assert_eq!(
            (p["boots"].clone(), p["turns"].clone(), p["tokens"].clone()),
            (json!(0), json!(0), json!(0)),
            "old totals are not attributed to any project: {p}"
        );
    }
    let shop = wf.orc_status(json!({"project_id": "shop"})).unwrap();
    assert_eq!(shop["channels"]["chat"], 2);
    // Schema 3 folds the old acceptance channel into the agent channel.
    assert_eq!(shop["channels"]["agent"], 1);
    assert!(shop["channels"].get("acceptance").is_none(), "{shop}");
    assert_eq!(
        messages(&h),
        before,
        "every message keeps id, sequence and project"
    );

    // The first boot records the singleton once and restores each agent.
    wf.recover().unwrap();
    let migrated = h.events_of("ORC.MIGRATION.COMPLETED");
    assert_eq!(migrated.len(), 1);
    assert_eq!(migrated[0]["legacyOrcId"], "orc-legacy0001");
    assert_eq!(migrated[0]["turns"], 3);
    assert_eq!(migrated[0]["tokens"], 120);
    assert_eq!(migrated[0]["projects"], json!(["default", "farm", "shop"]));
    let restored: Vec<_> = h
        .events_of("ORC.PROJECT.RESTORED")
        .iter()
        .map(|e| e["projectId"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(restored, ["default", "shop"], "only agents with context");
    assert_eq!(
        wf.orc_status(json!({"project_id": "farm"})).unwrap()["boots"],
        1
    );

    // The shop agent keeps the shop's history and nothing else.
    wf.orc_chat(
        json!({"text": "next question", "project_id": "shop"}),
        "local:test",
    )
    .unwrap();
    let prompt = &h.chat.calls()[0].prompt;
    assert!(prompt.contains("hello from shop"), "{prompt}");
    assert!(!prompt.contains("hello from default"), "{prompt}");
    let shop_after = wf.orc_status(json!({"project_id": "shop"})).unwrap();
    assert_eq!(shop_after["orc_id"], shop["orc_id"]);
    assert_eq!(shop_after["turns"], 1);
    drop(wf);

    // Reopening migrates nothing again.
    let wf = h.open();
    wf.recover().unwrap();
    assert_eq!(h.events_of("ORC.MIGRATION.COMPLETED").len(), 1);
    let again = wf.orc_status(json!({"project_id": "shop"})).unwrap();
    assert_eq!(again["orc_id"], shop["orc_id"]);
    assert_eq!(again["turns"], 1);
    assert_eq!(again["boots"], 2);
    let conn = rusqlite::Connection::open(db_path(&h)).unwrap();
    let version: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, tamma_workflows::db::SCHEMA_VERSION.to_string());
}

#[test]
fn schema_1_singleton_with_no_messages_or_projects() {
    let h = Harness::new();
    let _wal = seed(
        &h,
        "DELETE FROM tasks; DELETE FROM bookmarks; DELETE FROM orc_messages; DELETE FROM schedules;",
    );
    let wf = h.open();
    assert_eq!(wf.orc_status(json!({})).unwrap()["projects"], json!([]));
    wf.recover().unwrap();
    let migrated = h.events_of("ORC.MIGRATION.COMPLETED");
    assert_eq!(migrated.len(), 1);
    assert_eq!(migrated[0]["projects"], json!([]));
    assert!(h.events_of("ORC.PROJECT.RESTORED").is_empty());
}

#[test]
fn a_new_database_has_no_agents_until_a_project_uses_tamma() {
    let h = Harness::new();
    let wf = h.open();
    wf.recover().unwrap();
    assert_eq!(wf.orc_status(json!({})).unwrap()["projects"], json!([]));
    assert!(h.events_of("ORC.MIGRATION.COMPLETED").is_empty());
    assert!(h.chat.calls().is_empty(), "an idle boot runs no model");
}

#[test]
fn a_database_from_a_newer_tamma_is_refused() {
    let h = Harness::new();
    drop(h.open());
    let conn = rusqlite::Connection::open(db_path(&h)).unwrap();
    conn.execute(
        "UPDATE meta SET value = '99' WHERE key = 'schema_version'",
        [],
    )
    .unwrap();
    drop(conn);
    let err = tamma_workflows::Workflows::open(h.config(), tamma_workflows::null_sink())
        .expect_err("a newer schema must not be opened");
    assert!(err.message.contains("newer Tamma"), "{}", err.message);
}

#[test]
fn reopening_after_an_older_daemon_restamped_schema_1_keeps_everything() {
    let h = Harness::new();
    drop(seed(&h, ""));
    let (shop_id, farm_id) = {
        let wf = h.open();
        wf.recover().unwrap();
        wf.orc_chat(
            json!({"text": "after upgrade", "project_id": "shop"}),
            "local:test",
        )
        .unwrap();
        let id = |p: &str| wf.orc_status(json!({"project_id": p})).unwrap()["orc_id"].clone();
        (id("shop"), id("farm"))
    };
    let backup = tamma_workflows::db::backup_path(&db_path(&h), 1);
    let backup_len = backup.metadata().unwrap().len();

    // 0.1.11 opens the file: it re-runs its schema (all IF NOT EXISTS), re-stamps version 1
    // and appends a message without the new columns.
    {
        let conn = rusqlite::Connection::open(db_path(&h)).unwrap();
        let schema_1 = SCHEMA_1.split("INSERT INTO").next().unwrap();
        conn.execute_batch(schema_1).unwrap();
        conn.execute_batch(
            "UPDATE meta SET value = '1' WHERE key = 'schema_version';
             INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body, state, created_at)
             VALUES ('m-old', 'steer', 'inbound', 'shop', 'steer.mirror', '{\"text\":\"from 0.1.11\"}', 'mirrored', '2026-11-30T00:00:00Z');",
        )
        .unwrap();
    }

    // Upgrading again succeeds and loses nothing.
    let wf = h.open();
    wf.recover().unwrap();
    let shop = wf.orc_status(json!({"project_id": "shop"})).unwrap();
    assert_eq!(shop["orc_id"], shop_id, "agent ids survive");
    assert_eq!(shop["turns"], 1, "counters survive");
    assert_eq!(
        shop["channels"]["steer"], 1,
        "the older daemon's message is kept"
    );
    assert_eq!(shop["channels"]["chat"], 4);
    assert_eq!(
        wf.orc_status(json!({"project_id": "farm"})).unwrap()["orc_id"],
        farm_id
    );
    assert_eq!(
        h.events_of("ORC.MIGRATION.COMPLETED").len(),
        1,
        "not re-recorded"
    );
    let version: String = rusqlite::Connection::open(db_path(&h))
        .unwrap()
        .query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, tamma_workflows::db::SCHEMA_VERSION.to_string());
    assert_eq!(
        backups(&h),
        ["workflows.sqlite.bak-1"],
        "the backup is taken once"
    );
    assert_eq!(
        backup.metadata().unwrap().len(),
        backup_len,
        "the original backup is kept"
    );
}
