//! Unified daemon persistence for person refusals ("a no stays a no").
//!
//! Three orthogonal scopes, all stored in `workflows.sqlite` and checked fail-closed:
//! 1. **Checkout-scoped exact-thing refusals (`checkout_action_refusals`):**
//!    Keyed by `(checkout_key, action_key, target, content_hash)`. Survives run end, run stop,
//!    app restart, and switching flows in the same checkout; separate across different checkouts
//!    of the same project. Cleared ONLY by an explicit person "yes" to that exact tuple.
//! 2. **Run/issue-scoped action-kind refusals (`run_action_kind_refusals`):**
//!    Keyed by `(scope_key, action_key)`. After a person says "no" or "left for now" to an action
//!    kind in a run, later actions of that kind go to the person at every automation level.
//!    A single-card "yes" does NOT clear this lock; ONLY an explicit "decide this by my settings
//!    again" (`clear_run_action_kind_refusal`) clears it.
//! 3. **Run/issue-scoped subject refusals (`run_subject_refusals`):**
//!    Keyed by `(scope_key, subject)`. Once a person rejects or gives a direction about a subject
//!    (`changed_tests`, `diagnosis`, `stuck_review`, `commit`, `plan`, `acceptance`), later
//!    decisions on that subject in the same root issue (including parts, replaced parts, and
//!    restarts) go to the person at levels 75, 95, 100, and 101 until the person accepts.

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::Result;

/// Notice shown on the card when the exact same thing was refused before.
pub const NOTICE_SAID_NO_BEFORE: &str = "You said no to this before.";
/// Notice shown on the card when the exact same thing was left for later before.
pub const NOTICE_LEFT_BEFORE: &str = "You left this before.";

/// Why a prior decision holds this item for the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalKind {
    No,
    Left,
}

impl RefusalKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::No => "no",
            Self::Left => "left",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "no" => Some(Self::No),
            "left" => Some(Self::Left),
            _ => None,
        }
    }

    pub const fn notice(self) -> &'static str {
        match self {
            Self::No => NOTICE_SAID_NO_BEFORE,
            Self::Left => NOTICE_LEFT_BEFORE,
        }
    }
}

/// Subject categories for run/issue-wide person-decision locks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalSubject {
    ChangedTests,
    Diagnosis,
    StuckReview,
    Commit,
    Plan,
    Acceptance,
}

impl RefusalSubject {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ChangedTests => "changed_tests",
            Self::Diagnosis => "diagnosis",
            Self::StuckReview => "stuck_review",
            Self::Commit => "commit",
            Self::Plan => "plan",
            Self::Acceptance => "acceptance",
        }
    }
}

/// Result of querying the refusal store before allowing an automated decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefusalCheck {
    /// No standing refusal applies; automation level may decide as usual.
    AllowedByLevel,
    /// Must ask the person regardless of automation level.
    AskPerson { notice: Option<&'static str> },
}

impl RefusalCheck {
    pub fn must_ask_person(&self) -> bool {
        matches!(self, Self::AskPerson { .. })
    }

    pub fn notice(&self) -> Option<&'static str> {
        match self {
            Self::AskPerson { notice } => *notice,
            Self::AllowedByLevel => None,
        }
    }
}

/// Normalizes a checkout folder path into a stable checkout key.
pub fn normalize_checkout_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let path = std::path::Path::new(trimmed);
    tamma_core::paths::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| trimmed.to_owned())
}

/// Records a checkout-scoped refusal (`no` or `left`) for one exact `(checkout, action, target, content)`.
pub fn record_checkout_refusal(
    conn: &Connection,
    checkout_key: &str,
    action_key: &str,
    target: &str,
    content_hash: &str,
    kind: RefusalKind,
    now: &str,
) -> Result<()> {
    if checkout_key.is_empty() || action_key.is_empty() || content_hash.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO checkout_action_refusals
            (checkout_key, action_key, target, content_hash, kind, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(checkout_key, action_key, target, content_hash) DO UPDATE SET
            kind = excluded.kind,
            recorded_at = excluded.recorded_at",
        params![
            checkout_key,
            action_key,
            target,
            content_hash,
            kind.as_str(),
            now
        ],
    )?;
    Ok(())
}

/// Clears ONLY the exact `(checkout_key, action_key, target, content_hash)` refusal when the
/// person explicitly approves that exact item. Never clears any other item or run-level lock.
pub fn clear_exact_checkout_refusal(
    conn: &Connection,
    checkout_key: &str,
    action_key: &str,
    target: &str,
    content_hash: &str,
) -> Result<()> {
    if checkout_key.is_empty() || action_key.is_empty() || content_hash.is_empty() {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM checkout_action_refusals
         WHERE checkout_key = ?1
           AND action_key = ?2
           AND target = ?3
           AND content_hash = ?4",
        params![checkout_key, action_key, target, content_hash],
    )?;
    Ok(())
}

/// Checks whether a checkout-scoped refusal requires asking the person.
///
/// Fails closed to `RefusalCheck::AskPerson { notice: None }` whenever:
/// - the database cannot be read, or
/// - `content_hash` is `None` / empty (the app cannot tell whether it is the same thing) and any
///   refusal exists for `(checkout_key, action_key)` in that checkout.
pub fn check_checkout_refusal(
    conn: &Connection,
    checkout_key: &str,
    action_key: &str,
    target: Option<&str>,
    content_hash: Option<&str>,
) -> RefusalCheck {
    if checkout_key.is_empty() || action_key.is_empty() {
        return RefusalCheck::AllowedByLevel;
    }
    let (Some(target), Some(content_hash)) = (
        target,
        content_hash.map(str::trim).filter(|s| !s.is_empty()),
    ) else {
        // Cannot tell whether this is the same thing: if any refusal exists for this checkout +
        // action, fail closed and ask the person.
        let any_res: std::result::Result<Option<i64>, rusqlite::Error> = conn
            .query_row(
                "SELECT 1 FROM checkout_action_refusals
                 WHERE checkout_key = ?1 AND action_key = ?2
                 LIMIT 1",
                params![checkout_key, action_key],
                |r| r.get(0),
            )
            .optional();
        return match any_res {
            Ok(Some(_)) | Err(_) => RefusalCheck::AskPerson { notice: None },
            Ok(None) => RefusalCheck::AllowedByLevel,
        };
    };
    let row_res: std::result::Result<Option<String>, rusqlite::Error> = conn
        .query_row(
            "SELECT kind FROM checkout_action_refusals
             WHERE checkout_key = ?1
               AND action_key = ?2
               AND target = ?3
               AND content_hash = ?4
             LIMIT 1",
            params![checkout_key, action_key, target, content_hash],
            |r| r.get(0),
        )
        .optional();
    match row_res {
        Ok(Some(raw)) => {
            let notice = RefusalKind::parse(&raw).map(RefusalKind::notice);
            RefusalCheck::AskPerson { notice }
        }
        Ok(None) => RefusalCheck::AllowedByLevel,
        // Unreadable record: fail closed and ask the person.
        Err(_) => RefusalCheck::AskPerson { notice: None },
    }
}

/// Records that the person refused or deferred `action_key` within `scope_key` (root run/issue).
/// Subsequent actions of `action_key` in this scope go to the person at every automation level
/// until `clear_run_action_kind_refusal` is explicitly called ("decide this by my settings again").
pub fn record_run_action_kind_refusal(
    conn: &Connection,
    scope_key: &str,
    action_key: &str,
    kind: RefusalKind,
    now: &str,
) -> Result<()> {
    if scope_key.is_empty() || action_key.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO run_action_kind_refusals (scope_key, action_key, kind, recorded_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(scope_key, action_key) DO UPDATE SET
            kind = excluded.kind,
            recorded_at = excluded.recorded_at",
        params![scope_key, action_key, kind.as_str(), now],
    )?;
    Ok(())
}

/// Explicitly clears the run-scoped action-kind lock when the person ticks
/// "decide this by my settings again" for `action_key`.
pub fn clear_run_action_kind_refusal(
    conn: &Connection,
    scope_key: &str,
    action_key: &str,
) -> Result<()> {
    if scope_key.is_empty() || action_key.is_empty() {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM run_action_kind_refusals
         WHERE scope_key = ?1 AND action_key = ?2",
        params![scope_key, action_key],
    )?;
    Ok(())
}

/// Whether a run-scoped refusal holds `action_key` for the person in `scope_key`.
/// Fails closed (`true`) on database read error.
pub fn has_run_action_kind_refusal(conn: &Connection, scope_key: &str, action_key: &str) -> bool {
    if scope_key.is_empty() || action_key.is_empty() {
        return false;
    }
    let res: std::result::Result<Option<i64>, rusqlite::Error> = conn
        .query_row(
            "SELECT 1 FROM run_action_kind_refusals
             WHERE scope_key = ?1 AND action_key = ?2
             LIMIT 1",
            params![scope_key, action_key],
            |r| r.get(0),
        )
        .optional();
    match res {
        Ok(Some(_)) | Err(_) => true,
        Ok(None) => false,
    }
}

/// Records that the person rejected or gave a direction about `subject` in `scope_key` (root
/// issue/run, spanning parts, replaced parts, debug runs, and restarts).
pub fn record_subject_refusal(
    conn: &Connection,
    scope_key: &str,
    subject: RefusalSubject,
    now: &str,
) -> Result<()> {
    if scope_key.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT INTO run_subject_refusals (scope_key, subject, recorded_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(scope_key, subject) DO UPDATE SET
            recorded_at = excluded.recorded_at",
        params![scope_key, subject.as_str(), now],
    )?;
    Ok(())
}

/// Clears a subject refusal ONLY when the person explicitly accepts that subject.
pub fn clear_subject_refusal(
    conn: &Connection,
    scope_key: &str,
    subject: RefusalSubject,
) -> Result<()> {
    if scope_key.is_empty() {
        return Ok(());
    }
    conn.execute(
        "DELETE FROM run_subject_refusals
         WHERE scope_key = ?1 AND subject = ?2",
        params![scope_key, subject.as_str()],
    )?;
    Ok(())
}

/// Whether `subject` in `scope_key` is locked to the person (at every automation level,
/// including 75, 95, 100, and 101). Fails closed (`true`) on database read error.
pub fn has_subject_refusal(conn: &Connection, scope_key: &str, subject: RefusalSubject) -> bool {
    if scope_key.is_empty() {
        return false;
    }
    let res: std::result::Result<Option<i64>, rusqlite::Error> = conn
        .query_row(
            "SELECT 1 FROM run_subject_refusals
             WHERE scope_key = ?1 AND subject = ?2
             LIMIT 1",
            params![scope_key, subject.as_str()],
            |r| r.get(0),
        )
        .optional();
    match res {
        Ok(Some(_)) | Err(_) => true,
        Ok(None) => false,
    }
}

/// Combined gate check: checks both checkout-scoped exact-thing refusal and run-scoped
/// action-kind refusal. Fails closed on any read error or uncertainty.
pub fn check_action_refusal(
    conn: &Connection,
    scope_key: &str,
    checkout_key: &str,
    action_key: &str,
    target: Option<&str>,
    content_hash: Option<&str>,
) -> RefusalCheck {
    let checkout_check =
        check_checkout_refusal(conn, checkout_key, action_key, target, content_hash);
    if checkout_check.must_ask_person() {
        return checkout_check;
    }
    if has_run_action_kind_refusal(conn, scope_key, action_key) {
        return RefusalCheck::AskPerson { notice: None };
    }
    RefusalCheck::AllowedByLevel
}
