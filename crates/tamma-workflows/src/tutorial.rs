//! The automation tutorial (owner decision 19): nothing runs by itself until the person has
//! finished it.
//!
//! Until a completion record for a current tutorial version exists, every routing decision is
//! made as if the automation level were 0: Tamma can still be used, and it asks for
//! everything. The gate lives here, in the background service, so no client can get around it
//! by skipping the screens.
//!
//! The record holds the three ticks (screens 2, 5 and 12), the starting level chosen on
//! screen 11, the tutorial version and the time. Finishing the tutorial also sets the
//! automation level to that choice, in the same transaction.
//!
//! **Where it is saved.** The Tamma AI account has no account-document API yet, so the record
//! is kept on this computer, in the workflow database (`meta` row [`META_KEY`]). See
//! [`account_sync_hook`] for the one place account sync plugs in. The record is checked again
//! every time it is read ([`satisfies`]), so a hand-written or damaged row turns nothing on. It
//! is not a security boundary: a process running as the same user can already change the
//! level in the same database. That waits for the sandbox and account sync.
//!
//! **Work nobody asked for.** [`Workflows::unprompted_work_allowed`] is the one check every
//! path that starts work by itself goes through: the background ticks (schedules, watchers,
//! offline peer messages, issue progress), restart recovery, wake-ups, peer wakes and every
//! workflow stage. While it says no, that work waits; nothing is dropped or failed.
//!
//! **Where the lists come from.** The screens that show what runs and what asks at a level
//! (4, 5, 11 and 12) and the always-ask list (6) are built from the action matrix's levels,
//! never written into the app. They read it through one function, [`shipped_matrix`], which
//! today returns a trimmed v2 fixture (`tutorial-matrix-v2.toml`). The app's tests and demo
//! mode read the same levels from a generated file, `tutorial-levels.json`, which a test keeps
//! equal to [`levels_json`].
//!
//! To switch to the shipped v2 matrix once `tamma_decide::matrix` lands:
//! 1. Replace the `pub use self::fixture::shipped_matrix;` line below with
//!    `pub use tamma_decide::matrix::shipped_matrix;`.
//! 2. Delete the `fixture` module and `tutorial-matrix-v2.toml`.
//! 3. Run `UPDATE_TUTORIAL_LEVELS=1 cargo test -p tamma-workflows --test tutorial_levels`.
//!    It rewrites `apps/desktop/src/test/fixtures/tutorial-levels.json` only if the levels
//!    differ.

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::meta;
// The one line to change when the shipped v2 matrix lands:
// `use tamma_decide::matrix::shipped_matrix;` (and delete `fixture` below).
pub use self::fixture::shipped_matrix;
use crate::error::{Result, WorkflowError};

/// The tutorial version the app shows today.
pub const TUTORIAL_VERSION: u32 = 1;

/// The oldest finished version that still turns automation on.
///
/// Raise this to [`TUTORIAL_VERSION`] whenever a new version changes a "must confirm" point
/// (the ticks on screens 2, 5 and 12, or what a level runs). People who finished an older
/// version then see the short update before automation turns back on. A version that only
/// rewords other screens leaves this alone.
pub const TUTORIAL_REQUIRED_VERSION: u32 = 1;

/// `meta` key holding the completion record.
pub const META_KEY: &str = "automation_tutorial";

/// The statements the person ticks, by screen. The suffix is the wording's version; change
/// it when the wording changes, together with [`TUTORIAL_REQUIRED_VERSION`].
pub const STATEMENTS: &[(u8, &str)] =
    &[(2, "ai-mistakes/1"), (5, "default-75/1"), (12, "turn-on/1")];

const MAX_TIME_LEN: usize = 40;

/// Whether `at` is an RFC 3339 time of a sensible length.
fn valid_time(at: &str) -> bool {
    at.len() <= MAX_TIME_LEN
        && time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).is_ok()
}

/// One ticked statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TutorialTick {
    pub screen: u8,
    pub statement: String,
    /// When the person ticked it (RFC 3339, from the app).
    pub at: String,
}

/// What finishing the tutorial records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TutorialRecord {
    pub version: u32,
    /// The starting level chosen on screen 11.
    pub level: u8,
    pub ticks: Vec<TutorialTick>,
    /// When the background service accepted it.
    pub completed_at: String,
    pub completed_by: String,
    /// False until the record has been saved to the Tamma AI account.
    #[serde(default)]
    pub synced_to_account: bool,
}

/// The stored completion record, if any. An unreadable record counts as none (fail closed).
pub fn record(conn: &Connection) -> Result<Option<TutorialRecord>> {
    Ok(meta(conn, META_KEY)?.and_then(|raw| serde_json::from_str(&raw).ok()))
}

/// Whether the record lets automation run: a current enough version, and a complete record.
/// Anything missing or malformed fails closed.
pub fn satisfies(record: Option<&TutorialRecord>) -> bool {
    record.is_some_and(|r| r.version >= TUTORIAL_REQUIRED_VERSION && well_formed(r))
}

/// Every statement ticked exactly once at a real time (with today's wording for today's
/// version), a level in range, and when and by whom it was finished.
fn well_formed(r: &TutorialRecord) -> bool {
    r.level <= 100
        && valid_time(&r.completed_at)
        && !r.completed_by.trim().is_empty()
        && r.ticks.len() == STATEMENTS.len()
        && STATEMENTS.iter().all(|(screen, statement)| {
            let mut on_screen = r.ticks.iter().filter(|t| t.screen == *screen);
            match (on_screen.next(), on_screen.next()) {
                (Some(t), None) => {
                    valid_time(&t.at)
                        && !t.statement.is_empty()
                        && (r.version != TUTORIAL_VERSION || t.statement == *statement)
                }
                _ => false,
            }
        })
}

/// Whether anything may run by itself on this computer.
pub fn automation_allowed(conn: &Connection) -> Result<bool> {
    Ok(satisfies(record(conn)?.as_ref()))
}

/// The state the app needs to decide what to show.
pub fn status_json(record: Option<&TutorialRecord>) -> Value {
    let done = satisfies(record);
    // Only a well-formed record counts as finished before. A malformed one is treated as
    // none: the person sees the full tutorial, and nothing from it (such as its level) is used.
    let prior = record.filter(|r| well_formed(r));
    json!({
        "version": TUTORIAL_VERSION,
        "required_version": TUTORIAL_REQUIRED_VERSION,
        "completed": done,
        // A finished but outdated tutorial is shown again as a short update.
        "needs_update": prior.is_some() && !done,
        "completed_version": prior.map(|r| r.version),
        "completed_at": prior.map(|r| r.completed_at.clone()),
        "level": prior.map(|r| r.level),
        "automation_paused": !done,
        "saved_to": if prior.is_some_and(|r| r.synced_to_account) { "account" } else { "this_computer" },
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompleteParams {
    pub version: u32,
    pub level: i64,
    pub ticks: Vec<TutorialTick>,
}

/// Checks a completion request: the current version, and exactly the three ticks with the
/// current wording.
pub(crate) fn validate(p: &CompleteParams) -> Result<()> {
    let refuse = |code: &str, message: String| {
        Err(
            WorkflowError::coded(tamma_core::ErrorCode::InvalidParams, code, message)
                .with_data(json!({ "code": code })),
        )
    };
    if p.version != TUTORIAL_VERSION {
        return refuse(
            "TUTORIAL.VERSION",
            format!(
                "this is tutorial version {}, not {}",
                TUTORIAL_VERSION, p.version
            ),
        );
    }
    if p.ticks.len() != STATEMENTS.len() {
        return refuse(
            "TUTORIAL.TICKS",
            "every statement must be ticked once".into(),
        );
    }
    for (screen, statement) in STATEMENTS {
        let found = p
            .ticks
            .iter()
            .filter(|t| t.screen == *screen && t.statement == *statement)
            .count();
        if found != 1 {
            return refuse(
                "TUTORIAL.TICKS",
                format!("the statement on screen {screen} must be ticked once"),
            );
        }
    }
    if p.ticks.iter().any(|t| !valid_time(&t.at)) {
        return refuse(
            "TUTORIAL.TICKS",
            "each tick needs the time it was made, as an RFC 3339 time".into(),
        );
    }
    Ok(())
}

pub(crate) fn store(conn: &Connection, record: &TutorialRecord) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        rusqlite::params![META_KEY, serde_json::to_string(record)?],
    )?;
    Ok(())
}

/// The place account sync plugs in.
///
/// TODO(account sync): when the Tamma AI account offers an account document (the same one
/// that will hold per-account level overrides, decision 18), push `record` there and set
/// `synced_to_account`, and on start pull it so a second device does not repeat the
/// tutorial. No such endpoint exists today, so the record stays on this computer.
pub(crate) fn account_sync_hook(_record: &TutorialRecord) {}

impl crate::service::Workflows {
    /// The one gate for work nobody asked for: model turns, network actions and remote polls
    /// that start by themselves (ticks, recovery, wake-ups, peer wakes, workflow stages). It
    /// says no until the automation tutorial is finished; callers leave that work waiting.
    pub fn unprompted_work_allowed(&self) -> Result<bool> {
        self.read(automation_allowed)
    }
}

/// The wording the app sends with an unfinished-tutorial refusal.
pub const REQUIRED_MESSAGE: &str =
    "Finish the automation tutorial in Tamma Desktop first. Until then, Tamma asks before everything it does.";

/// Test support: records the tutorial as finished in the workflow database under `dir`
/// (`TAMMA_HOME/workflows`), with a complete record at level 75, as the app would. Test
/// harnesses use it because most tests are about what runs. Like any process running as the
/// same user, it can write this row; see the module notes.
#[doc(hidden)]
pub mod testing {
    use std::path::Path;

    /// Writes a complete finished-tutorial record. Creates the `meta` table if the database is
    /// new; the workflow database's migrations create the rest on first open.
    pub fn seed_finished(dir: &Path) -> crate::Result<()> {
        std::fs::create_dir_all(dir).map_err(|e| crate::WorkflowError::internal(e.to_string()))?;
        let conn = rusqlite::Connection::open(dir.join("workflows.sqlite"))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )?;
        let at = "2026-11-28T00:00:00.000Z";
        let record = super::TutorialRecord {
            version: super::TUTORIAL_VERSION,
            level: 75,
            ticks: super::STATEMENTS
                .iter()
                .map(|(screen, statement)| super::TutorialTick {
                    screen: *screen,
                    statement: (*statement).to_owned(),
                    at: at.to_owned(),
                })
                .collect(),
            completed_at: at.to_owned(),
            completed_by: "local:test".to_owned(),
            synced_to_account: false,
        };
        super::store(&conn, &record)
    }
}

/// The v2 matrix as the tutorial reads it: the levels, descriptions and locks from the
/// shipped matrix (or, until it lands, the fixture). The app builds every list from this.
pub fn levels_json() -> Value {
    let m = shipped_matrix();
    json!({
        "matrix_version": m.version,
        "dial": {
            "min": m.dial.min,
            "max": m.dial.max,
            "default": m.dial.default,
            "never": m.dial.never,
        },
        "actions": m.actions.iter().map(|a| json!({
            "id": a.id,
            "level": a.level,
            "about": a.about,
            "locked": a.locked,
        })).collect::<Vec<_>>(),
    })
}

/// A stand-in for `tamma_decide::matrix` with the same names and field shapes
/// (`shipped_matrix()`, `ActionMatrix { version, dial, actions }`, `MatrixAction { id, level,
/// about, locked }`), read from a trimmed copy of the v2 matrix.
mod fixture {
    use std::sync::LazyLock;

    use serde::Deserialize;

    const FIXTURE_TOML: &str = include_str!("tutorial-matrix-v2.toml");

    #[derive(Debug, Deserialize)]
    pub struct DialSpec {
        pub min: u8,
        pub max: u8,
        pub default: u8,
        pub never: u8,
    }

    #[derive(Debug, Deserialize)]
    pub struct MatrixAction {
        pub id: String,
        pub level: u8,
        pub about: String,
        #[serde(default)]
        pub locked: bool,
    }

    #[derive(Debug, Deserialize)]
    pub struct ActionMatrix {
        pub schema: String,
        pub version: u32,
        pub dial: DialSpec,
        #[serde(rename = "action")]
        pub actions: Vec<MatrixAction>,
    }

    /// The v2 matrix fixture, parsed once.
    pub fn shipped_matrix() -> &'static ActionMatrix {
        static MATRIX: LazyLock<ActionMatrix> = LazyLock::new(|| {
            #[allow(clippy::expect_used)]
            let m: ActionMatrix =
                toml::from_str(FIXTURE_TOML).expect("the tutorial matrix fixture parses");
            m
        });
        &MATRIX
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixture_is_the_v2_matrix() {
        let m = shipped_matrix();
        assert_eq!(m.schema, "tamma.action-matrix/2");
        assert_eq!(m.dial.default, 75);
        assert_eq!(m.dial.never, 101);
        let level = |id: &str| m.actions.iter().find(|a| a.id == id).map(|a| a.level);
        // The five examples on screen 3.
        assert_eq!(level("fs.read"), Some(1));
        assert_eq!(level("fs.write"), Some(25));
        assert_eq!(level("git.commit"), Some(30));
        assert_eq!(level("git.push"), Some(60));
        assert_eq!(level("forge.pr.merge.default"), Some(95));
        let locked: Vec<_> = m
            .actions
            .iter()
            .filter(|a| a.locked)
            .map(|a| a.id.as_str())
            .collect();
        assert_eq!(
            locked,
            [
                "account.credentials.change",
                "fs.write.agent_permissions",
                "governance.change"
            ]
        );
        assert!(m
            .actions
            .iter()
            .filter(|a| a.locked)
            .all(|a| a.level == 101));
    }
}
