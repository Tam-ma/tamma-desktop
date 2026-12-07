//! Named, transactional schema migrations.
//!
//! Each migration runs inside its own `BEGIN IMMEDIATE` transaction together with its ledger
//! row, so a crash mid-upgrade leaves the previous version intact. Migrations are applied by the
//! writer before the daemon opens its IPC endpoint.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior};

use crate::error::StoreError;

/// Ordered migration list. Names are permanent; never edit an applied migration.
pub const MIGRATIONS: &[(&str, &str)] = &[
    (
        "0001_dcb_events",
        include_str!("migrations/0001_dcb_events.sql"),
    ),
    (
        "0002_projections",
        include_str!("migrations/0002_projections.sql"),
    ),
    (
        "0003_command_receipts",
        include_str!("migrations/0003_command_receipts.sql"),
    ),
    ("0004_blobs", include_str!("migrations/0004_blobs.sql")),
    (
        "0005_dcb_events_no_replace",
        include_str!("migrations/0005_dcb_events_no_replace.sql"),
    ),
    (
        "0006_shred_keys",
        include_str!("migrations/0006_shred_keys.sql"),
    ),
];

/// SQL that creates only the projection read models (used for in-memory historical replay).
pub const PROJECTION_SCHEMA: &str = include_str!("migrations/0002_projections.sql");

const LEDGER: &str = "CREATE TABLE IF NOT EXISTS schema_migrations (
    name       TEXT PRIMARY KEY,
    applied_at TEXT NOT NULL
) WITHOUT ROWID";

/// Applies every pending migration. Returns the names that were applied in this call.
pub fn migrate(conn: &mut Connection) -> Result<Vec<&'static str>, StoreError> {
    migrate_to(conn, MIGRATIONS.len())
}

/// Applies pending migrations up to (and excluding) index `limit`. Exposed for upgrade tests.
pub fn migrate_to(conn: &mut Connection, limit: usize) -> Result<Vec<&'static str>, StoreError> {
    conn.execute_batch(LEDGER)?;
    let mut applied = Vec::new();
    for (name, sql) in MIGRATIONS.iter().take(limit) {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let done: Option<String> = tx
            .query_row(
                "SELECT name FROM schema_migrations WHERE name = ?1",
                [name],
                |r| r.get(0),
            )
            .optional()?;
        if done.is_none() {
            tx.execute_batch(sql)?;
            tx.execute(
                "INSERT INTO schema_migrations (name, applied_at) VALUES (?1, ?2)",
                rusqlite::params![name, tamma_core::now_rfc3339()],
            )?;
            applied.push(*name);
        }
        tx.commit()?;
    }
    Ok(applied)
}

/// Names of applied migrations, in order.
pub fn applied(conn: &Connection) -> Result<Vec<String>, StoreError> {
    let mut stmt = conn.prepare("SELECT name FROM schema_migrations ORDER BY name")?;
    let rows = stmt.query_map([], |r| r.get(0))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_idempotent_and_resumable() {
        let mut conn = Connection::open_in_memory().unwrap();
        let first = migrate_to(&mut conn, 2).unwrap();
        assert_eq!(first, vec!["0001_dcb_events", "0002_projections"]);
        let rest = migrate(&mut conn).unwrap();
        assert_eq!(
            rest,
            vec![
                "0003_command_receipts",
                "0004_blobs",
                "0005_dcb_events_no_replace",
                "0006_shred_keys"
            ]
        );
        assert!(migrate(&mut conn).unwrap().is_empty());
        assert_eq!(applied(&conn).unwrap().len(), MIGRATIONS.len());
    }
}
