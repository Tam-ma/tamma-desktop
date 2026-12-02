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
//! [`account_sync_hook`] for the one place account sync plugs in.
//!
//! **Where the lists come from.** The screens that show what runs and what asks at a level
//! (4, 5, 11 and 12) and the always-ask list (6) are built from the action matrix's levels,
//! never written into the app. They read it through one function, [`shipped_matrix`], which
//! today returns a trimmed v2 fixture (`tutorial-matrix-v2.toml`). When the shipped v2 matrix
//! lands (`tamma_decide::matrix`), one `use` line at the top of this module switches to it.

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

/// Whether the record lets automation run.
pub fn satisfies(record: Option<&TutorialRecord>) -> bool {
    record.is_some_and(|r| r.version >= TUTORIAL_REQUIRED_VERSION)
}

/// Whether anything may run by itself on this computer.
pub fn automation_allowed(conn: &Connection) -> Result<bool> {
    Ok(satisfies(record(conn)?.as_ref()))
}

/// The state the app needs to decide what to show.
pub fn status_json(record: Option<&TutorialRecord>) -> Value {
    let done = satisfies(record);
    json!({
        "version": TUTORIAL_VERSION,
        "required_version": TUTORIAL_REQUIRED_VERSION,
        "completed": done,
        // A finished but outdated tutorial is shown again as a short update.
        "needs_update": record.is_some() && !done,
        "completed_version": record.map(|r| r.version),
        "completed_at": record.map(|r| r.completed_at.clone()),
        "level": record.map(|r| r.level),
        "automation_paused": !done,
        "saved_to": if record.is_some_and(|r| r.synced_to_account) { "account" } else { "this_computer" },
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
    if p.ticks
        .iter()
        .any(|t| t.at.trim().is_empty() || t.at.len() > MAX_TIME_LEN)
    {
        return refuse(
            "TUTORIAL.TICKS",
            "each tick needs the time it was made".into(),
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
