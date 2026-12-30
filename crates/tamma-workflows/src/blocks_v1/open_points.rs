//! Guarantee 6 (`open-points`): durable per-run work list (versions, authors, check status,
//! person decision, changed files), durable open-points list saved in the same transaction as the
//! step, single points card builder, unfolded "Still open" status line, and `more`/`sections` card
//! presentation.
//!
//! Rules enforced here:
//! - No finished result (`ends_as_done == true`) may be reported while any point is open, or if
//!   the open-points table cannot be read (fail closed).
//! - No open point ever blocks starting an AI step (so nothing blocks a step's own repair).
//! - "Work on it again" appears on the points card ONLY in a block with one result besides
//!   `"stopped"` and no `state` fields.
//! - A part that cannot be shown (`showable == false`) removes "Take the part" / "Take it as it
//!   is" for both the person and the Orchestrator, and explains why.
//! - Points settled by a tick reopen on any later work, EXCEPT `Wish` and points marked
//!   `settled_for_good` (e.g. a used-up limit settled by "Go on: the flow now does something else").

use rusqlite::{params, Connection, TransactionBehavior};

use crate::error::{Result, WorkflowError};

use super::approvals::OpenPointKind;
use super::one_move::global_run_locks;

/// Ensures `blocks_v1_work_items` and `blocks_v1_open_points` tables exist.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS blocks_v1_work_items (
            run_id TEXT NOT NULL,
            item_key TEXT NOT NULL,
            version INTEGER NOT NULL,
            digest TEXT NOT NULL,
            author_conversation_id TEXT,
            check_status TEXT NOT NULL,
            person_decision TEXT NOT NULL,
            is_changed_files INTEGER NOT NULL DEFAULT 0,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (run_id, item_key)
        );
        CREATE TABLE IF NOT EXISTS blocks_v1_open_points (
            run_id TEXT NOT NULL,
            point_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            reason TEXT NOT NULL,
            subject_key TEXT NOT NULL,
            subject_version INTEGER NOT NULL,
            settled_for_version INTEGER,
            settled_for_good INTEGER NOT NULL DEFAULT 0,
            settled_at TEXT,
            showable INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            PRIMARY KEY (run_id, point_id)
        );",
    )?;
    let has_settled_at: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('blocks_v1_open_points') WHERE name = 'settled_at'",
        [],
        |r| r.get(0),
    )?;
    if has_settled_at == 0 {
        conn.execute(
            "ALTER TABLE blocks_v1_open_points ADD COLUMN settled_at TEXT",
            [],
        )?;
    }
    Ok(())
}

/// Check status of a work item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    NotChecked,
    Passed,
    NotGood,
    NotAllowed,
    LeftOut,
}

impl CheckStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotChecked => "not_checked",
            Self::Passed => "passed",
            Self::NotGood => "not_good",
            Self::NotAllowed => "not_allowed",
            Self::LeftOut => "left_out",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "not_checked" => Some(Self::NotChecked),
            "passed" => Some(Self::Passed),
            "not_good" => Some(Self::NotGood),
            "not_allowed" => Some(Self::NotAllowed),
            "left_out" => Some(Self::LeftOut),
            _ => None,
        }
    }
}

/// Person's decision on a work item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonDecision {
    Pending,
    Yes,
    No,
}

impl PersonDecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Yes => "yes",
            Self::No => "no",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(Self::Pending),
            "yes" => Some(Self::Yes),
            "no" => Some(Self::No),
            _ => None,
        }
    }
}

/// One tracked work item in a run's work list (a task document or changed files).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkItem {
    pub run_id: String,
    pub item_key: String,
    pub version: u32,
    pub digest: String,
    pub author_conversation_id: Option<String>,
    pub check_status: CheckStatus,
    pub person_decision: PersonDecision,
    pub is_changed_files: bool,
}

/// One durable open point on a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPoint {
    pub run_id: String,
    pub point_id: String,
    pub kind: OpenPointKind,
    pub reason: String,
    pub subject_key: String,
    pub subject_version: u32,
    /// When set, the point was settled by a tick for this version (reopens on newer work unless
    /// `kind == OpenPointKind::Wish` or `settled_for_good == true`).
    pub settled_for_version: Option<u32>,
    /// True when settled permanently (e.g. a used-up limit settled by "Go on: the flow now does
    /// something else").
    pub settled_for_good: bool,
    /// False when the underlying work/part cannot be shown (blocks "Take the part" / "Take it as
    /// it is" for both person and Orchestrator).
    pub showable: bool,
}

impl OpenPoint {
    /// Whether this point is currently unsettled (blocks finished reports, levels, and Orchestrator).
    pub fn is_open(&self) -> bool {
        if self.settled_for_good {
            return false;
        }
        if self.kind == OpenPointKind::UnreadableMessage {
            // Unreadable messages are never settled by a tick for a version; only `settled_for_good`
            // (via explicit "Take it as it is" on the points card) clears them.
            return true;
        }
        self.settled_for_version != Some(self.subject_version)
    }
}

pub fn kind_as_str(kind: OpenPointKind) -> &'static str {
    match kind {
        OpenPointKind::Failed => "failed",
        OpenPointKind::NotDone => "not_done",
        OpenPointKind::Check => "check",
        OpenPointKind::Part => "part",
        OpenPointKind::Refused => "refused",
        OpenPointKind::Limit => "limit",
        OpenPointKind::Wish => "wish",
        OpenPointKind::HandedOver => "handed_over",
        OpenPointKind::UnreadableMessage => "unreadable_message",
    }
}

pub fn kind_from_str(s: &str) -> Option<OpenPointKind> {
    match s {
        "failed" => Some(OpenPointKind::Failed),
        "not_done" => Some(OpenPointKind::NotDone),
        "check" => Some(OpenPointKind::Check),
        "part" => Some(OpenPointKind::Part),
        "refused" => Some(OpenPointKind::Refused),
        "limit" => Some(OpenPointKind::Limit),
        "wish" => Some(OpenPointKind::Wish),
        "handed_over" => Some(OpenPointKind::HandedOver),
        "unreadable_message" => Some(OpenPointKind::UnreadableMessage),
        _ => None,
    }
}

/// Atomically saves a step's work-item update and any new/updated open points in one immediate
/// transaction under the per-run lock.
pub fn save_step_work_and_points(
    conn: &mut Connection,
    run_id: &str,
    work_item: Option<&WorkItem>,
    points: &[OpenPoint],
    reopen_prior_settled: bool,
    now: &str,
) -> Result<()> {
    if let Some(item) = work_item {
        if item.run_id != run_id {
            return Err(WorkflowError::invalid(
                "work item run_id does not match locked run_id",
            ));
        }
    }
    for pt in points {
        if pt.run_id != run_id {
            return Err(WorkflowError::invalid(
                "open point run_id does not match locked run_id",
            ));
        }
    }
    global_run_locks().with_lock(run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(item) = work_item {
            tx.execute(
                "INSERT INTO blocks_v1_work_items (
                    run_id, item_key, version, digest, author_conversation_id,
                    check_status, person_decision, is_changed_files, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                ON CONFLICT(run_id, item_key) DO UPDATE SET
                    version = excluded.version,
                    digest = excluded.digest,
                    author_conversation_id = excluded.author_conversation_id,
                    check_status = excluded.check_status,
                    person_decision = excluded.person_decision,
                    is_changed_files = excluded.is_changed_files,
                    updated_at = excluded.updated_at",
                params![
                    item.run_id,
                    item.item_key,
                    i64::from(item.version),
                    item.digest,
                    item.author_conversation_id,
                    item.check_status.as_str(),
                    item.person_decision.as_str(),
                    i64::from(item.is_changed_files),
                    now,
                ],
            )?;
        }
        if reopen_prior_settled {
            // Any later work reopens previously tick-settled points, EXCEPT `wish` and points
            // settled for good (`settled_for_good = 1`).
            tx.execute(
                "UPDATE blocks_v1_open_points
                 SET settled_for_version = NULL
                 WHERE run_id = ?1
                   AND settled_for_good = 0
                   AND kind != 'wish'
                   AND settled_for_version IS NOT NULL",
                params![run_id],
            )?;
        }
        for pt in points {
            tx.execute(
                "INSERT INTO blocks_v1_open_points (
                    run_id, point_id, kind, reason, subject_key, subject_version,
                    settled_for_version, settled_for_good, showable, created_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                ON CONFLICT(run_id, point_id) DO UPDATE SET
                    kind = excluded.kind,
                    reason = excluded.reason,
                    subject_key = excluded.subject_key,
                    subject_version = excluded.subject_version,
                    settled_for_version = excluded.settled_for_version,
                    settled_for_good = excluded.settled_for_good,
                    showable = excluded.showable",
                params![
                    pt.run_id,
                    pt.point_id,
                    kind_as_str(pt.kind),
                    pt.reason,
                    pt.subject_key,
                    i64::from(pt.subject_version),
                    pt.settled_for_version.map(i64::from),
                    i64::from(pt.settled_for_good),
                    i64::from(pt.showable),
                    now,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    })
}

/// Lists all points (open and settled) for `run_id` in deterministic order.
pub fn list_points(conn: &Connection, run_id: &str) -> Result<Vec<OpenPoint>> {
    let mut stmt = conn.prepare(
        "SELECT run_id, point_id, kind, reason, subject_key, subject_version,
                settled_for_version, settled_for_good, showable
         FROM blocks_v1_open_points
         WHERE run_id = ?1
         ORDER BY created_at ASC, point_id ASC",
    )?;
    let rows = stmt
        .query_map(params![run_id], |r| {
            let kind_str: String = r.get(2)?;
            let kind = kind_from_str(&kind_str).ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    format!("unknown open point kind `{kind_str}`").into(),
                )
            })?;
            let ver_raw: i64 = r.get(5)?;
            let subject_version = u32::try_from(ver_raw).map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    5,
                    rusqlite::types::Type::Integer,
                    "subject_version out of range".into(),
                )
            })?;
            let settled_raw: Option<i64> = r.get(6)?;
            let settled_for_version = settled_raw
                .map(|v| {
                    u32::try_from(v).map_err(|_| {
                        rusqlite::Error::FromSqlConversionFailure(
                            6,
                            rusqlite::types::Type::Integer,
                            "settled_for_version out of range".into(),
                        )
                    })
                })
                .transpose()?;
            Ok(OpenPoint {
                run_id: r.get(0)?,
                point_id: r.get(1)?,
                kind,
                reason: r.get(3)?,
                subject_key: r.get(4)?,
                subject_version,
                settled_for_version,
                settled_for_good: r.get::<_, i64>(7)? != 0,
                showable: r.get::<_, i64>(8)? != 0,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Settles `point_ids` for their current version (or for good when `for_good == true`, e.g.
/// "Take it as it is" on the points card or "Go on: the flow now does something else" for a limit).
pub fn settle_points(
    conn: &mut Connection,
    run_id: &str,
    point_ids: &[String],
    for_good: bool,
) -> Result<()> {
    global_run_locks().with_lock(run_id, || {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for pid in point_ids {
            let changed = if for_good {
                tx.execute(
                    "UPDATE blocks_v1_open_points
                     SET settled_for_good = 1, settled_for_version = subject_version
                     WHERE run_id = ?1 AND point_id = ?2 AND showable = 1",
                    params![run_id, pid],
                )?
            } else {
                tx.execute(
                    "UPDATE blocks_v1_open_points
                     SET settled_for_version = subject_version
                     WHERE run_id = ?1 AND point_id = ?2 AND kind != 'unreadable_message' AND showable = 1",
                    params![run_id, pid],
                )?
            };
            if changed > 0 {
                if let Some(wish_id) = pid.strip_prefix("wish:") {
                    tx.execute(
                        "UPDATE blocks_v1_wishes
                         SET task_settled = 1
                         WHERE run_id = ?1 AND wish_id = ?2",
                        params![run_id, wish_id],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    })
}

/// Whether a finished block report (`ends_as_done == true`) may be sent.
/// Fails closed if `blocks_v1_open_points` cannot be read or if any point is still open.
pub fn can_report_finished(conn: &Connection, run_id: &str, ends_as_done: bool) -> bool {
    if !ends_as_done {
        return true;
    }
    match list_points(conn, run_id) {
        Ok(points) => points.iter().all(|p| !p.is_open()),
        Err(_) => false,
    }
}

/// No open point ever blocks starting an AI step (so nothing blocks a step's own repair).
pub const fn open_points_block_ai_start() -> bool {
    false
}

/// A rendered section extracted from one or more step texts for a question card or end report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedSection {
    pub heading: String,
    pub source_step: String,
    pub body: Option<String>,
}

/// Extracts requested `sections` (markdown `#` headings) from `(step_id, text)` pairs.
/// When two texts share the same heading, both are returned; when a heading is missing from all
/// texts, a single entry with `body: None` is returned so the card names the missing heading.
pub fn extract_sections(
    requested_headings: &[String],
    texts: &[(String, String)],
) -> Vec<RenderedSection> {
    let mut out = Vec::new();
    for heading in requested_headings {
        let mut found_any = false;
        for (step_id, text) in texts {
            if let Some(body) = extract_heading_body(text, heading) {
                found_any = true;
                out.push(RenderedSection {
                    heading: heading.clone(),
                    source_step: step_id.clone(),
                    body: Some(body),
                });
            }
        }
        if !found_any {
            out.push(RenderedSection {
                heading: heading.clone(),
                source_step: String::new(),
                body: None,
            });
        }
    }
    out
}

fn extract_heading_body(text: &str, target_heading: &str) -> Option<String> {
    let needle = target_heading.trim().to_ascii_lowercase();
    let mut capturing = false;
    let mut cap_level = 0usize;
    let mut buf = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if hashes > 0 && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            let title = trimmed[hashes + 1..].trim().to_ascii_lowercase();
            if capturing {
                if hashes <= cap_level {
                    break;
                }
                buf.push(line);
            } else if title == needle {
                capturing = true;
                cap_level = hashes;
            }
        } else if capturing {
            buf.push(line);
        }
    }
    if capturing {
        let joined = buf.join("\n").trim().to_owned();
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    } else {
        None
    }
}

/// Unfolded status summary line placed directly under every question (never folded into `more`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardPointsSummary {
    /// Always unfolded: `"Nothing is open"`, `"Still open: ..."`, or `"It can't be read what is open"`.
    pub status_line: String,
    /// Separate unfolded line listing points taken as they are (empty when none).
    pub accepted_as_is_line: Option<String>,
    /// True when open points could not be read (no tick, no finished report, only "Try again" / "End the run").
    pub unreadable: bool,
}

/// Builds the unfolded status line directly under a question from a pre-loaded points slice.
fn summarize_points_slice(points: &[OpenPoint]) -> CardPointsSummary {
    let open: Vec<&OpenPoint> = points.iter().filter(|p| p.is_open()).collect();
    let accepted: Vec<&OpenPoint> = points.iter().filter(|p| !p.is_open()).collect();
    let status_line = if open.is_empty() {
        "Nothing is open".to_owned()
    } else {
        let reasons: Vec<&str> = open.iter().map(|p| p.reason.as_str()).collect();
        format!("Still open: {}", reasons.join("; "))
    };
    let accepted_as_is_line = if accepted.is_empty() {
        None
    } else {
        let reasons: Vec<&str> = accepted.iter().map(|p| p.reason.as_str()).collect();
        Some(format!("Taken as they are: {}", reasons.join("; ")))
    };
    CardPointsSummary {
        status_line,
        accepted_as_is_line,
        unreadable: false,
    }
}

/// Builds the unfolded status line directly under a question from the run's durable points.
pub fn build_card_points_summary(conn: &Connection, run_id: &str) -> CardPointsSummary {
    match list_points(conn, run_id) {
        Ok(points) => summarize_points_slice(&points),
        Err(_) => CardPointsSummary {
            status_line: "It can't be read what is open".to_owned(),
            accepted_as_is_line: None,
            unreadable: true,
        },
    }
}

/// Buttons offered on the single points card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointsCardButton {
    TakeAsIs,
    WorkOnItAgain,
    TryAgain,
    EndTheRun,
}

/// Single points card shown before a finished report (or `stopped` with unseen points) or when
/// an outer counter is `at_limit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointsCard {
    pub summary: CardPointsSummary,
    pub buttons: Vec<PointsCardButton>,
    pub unshowable_reason: Option<String>,
    pub folded_more: Option<String>,
    pub sections: Vec<RenderedSection>,
}

/// Builds the single points card for `run_id`.
///
/// - When open points cannot be read: only `[TryAgain, EndTheRun]` (no tick, no `TakeAsIs`).
/// - When any open `Part` (or work item) has `showable == false`: removes `TakeAsIs` and sets
///   `unshowable_reason` so neither the person nor the Orchestrator can take unshowable work.
/// - `WorkOnItAgain` is included ONLY when `block_single_result_no_state == true` (the block has
///   one result besides `"stopped"` and no `state` fields).
pub fn build_points_card(
    conn: &Connection,
    run_id: &str,
    block_single_result_no_state: bool,
    folded_more: Option<String>,
    sections: Vec<RenderedSection>,
) -> PointsCard {
    let Ok(points) = list_points(conn, run_id) else {
        return PointsCard {
            summary: CardPointsSummary {
                status_line: "It can't be read what is open".to_owned(),
                accepted_as_is_line: None,
                unreadable: true,
            },
            buttons: vec![PointsCardButton::TryAgain, PointsCardButton::EndTheRun],
            unshowable_reason: None,
            folded_more,
            sections,
        };
    };
    let summary = summarize_points_slice(&points);
    let unshowable = points.iter().find(|p| p.is_open() && !p.showable);
    let mut buttons = Vec::new();
    let unshowable_reason = if let Some(pt) = unshowable {
        Some(format!(
            "Cannot be taken as it is because the work could not be shown ({})",
            pt.reason
        ))
    } else {
        buttons.push(PointsCardButton::TakeAsIs);
        None
    };
    if block_single_result_no_state {
        buttons.push(PointsCardButton::WorkOnItAgain);
    }
    buttons.push(PointsCardButton::EndTheRun);

    PointsCard {
        summary,
        buttons,
        unshowable_reason,
        folded_more,
        sections,
    }
}
