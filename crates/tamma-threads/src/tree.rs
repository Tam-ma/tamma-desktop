//! D9-1: the durable thread / sub-thread tree.
//!
//! * Every tree transition commits **before** its side effect (provider turn, worktree
//!   checkout or removal) and is generation-fenced: a stale attempt's result is discarded.
//! * Children signal parents through durable `child_notices` written atomically with the child
//!   transition, plus a uniquely keyed `wake_effects` row. Wakes are drained after commit, on
//!   startup ([`Threads::recover`]) and never by polling; a crash between commit and delivery
//!   re-delivers exactly once (consumed notices are recorded).
//! * Message modes: `queue` is a durable FIFO; `steer` lands on the running turn (or the next
//!   boundary for adapters without a live steer channel) and is silently mirrored into the
//!   parent's context — zero parent turns and tokens; `restart` / `interrupt` seals the active
//!   attempt and fences its callbacks; `auto` reports the mode it chose.
//! * Cancellation fences the whole subtree in one transaction, then settles checkouts:
//!   dirty or foreign content is preserved and every cleanup outcome stays inspectable.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension, Row, Transaction};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::config::{self, Resolved};
use crate::error::{codes, Result, ThreadsError};
use crate::events::ev;
use crate::providers::{model_family, TurnRequest, TurnResult};
use crate::service::{canonical_dir, parse, receipt_lookup, receipt_store, Threads};

/// Every work state.
pub const WORK_STATES: &[&str] = &[
    "idle",
    "working",
    "waiting_for_children",
    "waiting_for_approval",
    "waiting_for_ci",
    "completed",
    "failed",
    "cancelled",
];

pub fn is_terminal(state: &str) -> bool {
    matches!(state, "completed" | "failed" | "cancelled")
}

/// The desktop `SubThreadStatus` for a work state.
pub fn desktop_status(state: &str) -> &'static str {
    match state {
        "idle" | "working" => "running",
        "waiting_for_children" | "waiting_for_approval" | "waiting_for_ci" => "waiting",
        "failed" => "error",
        _ => "done",
    }
}

/// Bounded text for summaries and events.
pub(crate) fn clip(s: &str, n: usize) -> String {
    tamma_core::redact::sanitize(s, n)
}

pub(crate) fn now() -> String {
    tamma_core::now_rfc3339()
}

/// One persisted thread.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadRow {
    pub thread_id: String,
    pub parent_thread_id: Option<String>,
    pub root_thread_id: String,
    pub root_workflow_id: Option<String>,
    pub project_id: String,
    pub kind: String,
    pub role_id: String,
    pub title: String,
    pub task: String,
    pub provider_instance_id: Option<String>,
    pub model_id: Option<String>,
    pub target_instance_id: Option<String>,
    pub options: Value,
    pub workspace_mode: String,
    pub workspace_state: String,
    pub repo_path: Option<String>,
    pub base_ref: Option<String>,
    pub worktree_id: Option<String>,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub work_state: String,
    pub autonomy_level: u8,
    pub depth: u32,
    pub generation: i64,
    pub cancel_fenced: bool,
    pub requires_approval: bool,
    pub one_shot: bool,
    pub panel_id: Option<String>,
    pub family: Option<String>,
    pub fork_of: Option<String>,
    pub fork_point: Option<i64>,
    pub turns: i64,
    pub tokens: i64,
    pub summary: Option<String>,
    pub last_error: Option<String>,
    /// Why the thread failed or stopped, as a closed code a phone can read (never prose).
    pub last_error_code: Option<crate::failure::FailureCode>,
    pub created_at: String,
    pub updated_at: String,
}

/// `threads.options` key holding the entry a person switched to for the next turn only.
pub(crate) const NEXT_TURN_START: &str = "next_turn_start";
pub(crate) const THREAD_COLS: &str = "thread_id, parent_thread_id, root_thread_id, root_workflow_id, project_id, kind, role_id, title, task, provider_instance_id, model_id, target_instance_id, options, workspace_mode, workspace_state, repo_path, base_ref, worktree_id, worktree_path, branch, work_state, autonomy_level, depth, generation, cancel_fenced, requires_approval, one_shot, panel_id, family, fork_of, fork_point, turns, tokens, summary, last_error, created_at, updated_at, last_error_code";

impl ThreadRow {
    pub(crate) fn from_row_pub(r: &Row<'_>) -> rusqlite::Result<Self> {
        Self::from_row(r)
    }

    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        let options: String = r.get(12)?;
        Ok(ThreadRow {
            thread_id: r.get(0)?,
            parent_thread_id: r.get(1)?,
            root_thread_id: r.get(2)?,
            root_workflow_id: r.get(3)?,
            project_id: r.get(4)?,
            kind: r.get(5)?,
            role_id: r.get(6)?,
            title: r.get(7)?,
            task: r.get(8)?,
            provider_instance_id: r.get(9)?,
            model_id: r.get(10)?,
            target_instance_id: r.get(11)?,
            options: serde_json::from_str(&options).unwrap_or_else(|_| json!({})),
            workspace_mode: r.get(13)?,
            workspace_state: r.get(14)?,
            repo_path: r.get(15)?,
            base_ref: r.get(16)?,
            worktree_id: r.get(17)?,
            worktree_path: r.get(18)?,
            branch: r.get(19)?,
            work_state: r.get(20)?,
            autonomy_level: u8::try_from(r.get::<_, i64>(21)?).unwrap_or(0),
            depth: u32::try_from(r.get::<_, i64>(22)?).unwrap_or(0),
            generation: r.get(23)?,
            cancel_fenced: r.get::<_, i64>(24)? != 0,
            requires_approval: r.get::<_, i64>(25)? != 0,
            one_shot: r.get::<_, i64>(26)? != 0,
            panel_id: r.get(27)?,
            family: r.get(28)?,
            fork_of: r.get(29)?,
            fork_point: r.get(30)?,
            turns: r.get(31)?,
            tokens: r.get(32)?,
            summary: r.get(33)?,
            last_error: r.get(34)?,
            created_at: r.get(35)?,
            updated_at: r.get(36)?,
            last_error_code: r
                .get::<_, Option<String>>(37)?
                .as_deref()
                .and_then(crate::failure::FailureCode::parse),
        })
    }

    /// The RPC view (local clients only; never an event payload).
    pub fn view(&self) -> Value {
        json!({
            "thread_id": self.thread_id,
            "parent_thread_id": self.parent_thread_id,
            "root_thread_id": self.root_thread_id,
            "root_workflow_id": self.root_workflow_id,
            "project_id": self.project_id,
            "kind": self.kind,
            "role_id": self.role_id,
            "title": self.title,
            "task": self.task,
            "provider_instance_id": self.provider_instance_id,
            "model_id": self.model_id,
            "target_instance_id": self.target_instance_id,
            "options": self.options,
            "workspace_mode": self.workspace_mode,
            "workspace_state": self.workspace_state,
            "repo_path": self.repo_path,
            "base_ref": self.base_ref,
            "worktree_id": self.worktree_id,
            "worktree_path": self.worktree_path,
            "branch": self.branch,
            "work_state": self.work_state,
            "status": desktop_status(&self.work_state),
            "autonomy_level": self.autonomy_level,
            "depth": self.depth,
            "generation": self.generation,
            "cancel_fenced": self.cancel_fenced,
            "requires_approval": self.requires_approval,
            "panel_id": self.panel_id,
            "family": self.family,
            "fork_of": self.fork_of,
            "fork_point": self.fork_point,
            "turns": self.turns,
            "tokens": self.tokens,
            "summary": self.summary,
            "last_error": self.last_error,
            "last_error_code": self.last_error_code.map(crate::failure::FailureCode::as_str),
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }

    pub fn is_child(&self) -> bool {
        self.parent_thread_id.is_some()
    }
}

pub(crate) fn load_thread(conn: &Connection, id: &str) -> Result<ThreadRow> {
    conn.query_row(
        &format!("SELECT {THREAD_COLS} FROM threads WHERE thread_id = ?1"),
        [id],
        ThreadRow::from_row,
    )
    .optional()?
    .ok_or_else(|| ThreadsError::not_found(format!("thread `{}` does not exist", clip(id, 64))))
}

fn children(conn: &Connection, parent: &str) -> Result<Vec<ThreadRow>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {THREAD_COLS} FROM threads WHERE parent_thread_id = ?1 ORDER BY created_at, thread_id"
    ))?;
    let rows = stmt
        .query_map([parent], ThreadRow::from_row)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// The subtree rooted at `id` (inclusive), parents before children.
/// The accounts an idle thread is waiting on because of their limits (its last attempt was
/// suspended only by limits). Empty for any other wait (sign-in, budget, approval, rules).
pub(crate) fn limits_waiting_on(conn: &Connection, row: &ThreadRow) -> Result<Vec<String>> {
    if row.work_state != "idle" {
        return Ok(Vec::new());
    }
    let output: Option<Option<String>> = conn
        .query_row(
            "SELECT output FROM thread_attempts WHERE thread_id = ?1 AND state = 'suspended'
               AND ordinal = (SELECT MAX(ordinal) FROM thread_attempts WHERE thread_id = ?1)",
            [&row.thread_id],
            |r| r.get(0),
        )
        .optional()?;
    let reason: Value = output
        .flatten()
        .and_then(|o| serde_json::from_str(&o).ok())
        .unwrap_or(Value::Null);
    Ok(reason["waiting_on"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str().map(str::to_owned))
        .collect())
}

pub(crate) fn subtree(conn: &Connection, id: &str) -> Result<Vec<ThreadRow>> {
    let mut out = vec![load_thread(conn, id)?];
    let mut i = 0;
    while i < out.len() {
        let kids = children(conn, &out[i].thread_id)?;
        out.extend(kids);
        i += 1;
    }
    Ok(out)
}

fn tree_node(
    c: &Connection,
    row: &ThreadRow,
    depth_offset: u32,
    project_scope: Option<&str>,
) -> Result<(Value, i64)> {
    let kids = children(c, &row.thread_id)?;
    let mut v = json!({
        "thread_id": row.thread_id,
        "role_id": row.role_id,
        "title": row.title,
        "work_state": row.work_state,
        "status": desktop_status(&row.work_state),
        "provider_instance_id": row.provider_instance_id,
        "model_id": row.model_id,
        "workspace_mode": row.workspace_mode,
        "branch": row.branch,
        "panel_id": row.panel_id,
        "depth": row.depth.saturating_add(depth_offset),
        "last_error": row.last_error,
        "last_error_code": row.last_error_code.map(crate::failure::FailureCode::as_str),
        "waiting_on": limits_waiting_on(c, row)?,
    });
    let mut nodes = Vec::with_capacity(kids.len());
    let mut count = 1i64;
    for k in &kids {
        if project_scope.is_some_and(|scope| k.project_id != scope) {
            continue;
        }
        let (child, child_count) = tree_node(c, k, depth_offset, project_scope)?;
        nodes.push(child);
        count += child_count;
    }
    v["children"] = json!(nodes);
    Ok((v, count))
}

/// Emits `THREAD.STATE.CHANGED` (+ the desktop `SUBTHREAD.STATUS.CHANGED` for children).
pub(crate) fn set_state(tx: &Transaction<'_>, row: &mut ThreadRow, to: &str) -> Result<()> {
    if row.work_state == to {
        return Ok(());
    }
    let from = std::mem::replace(&mut row.work_state, to.to_owned());
    row.updated_at = now();
    tx.execute(
        "UPDATE threads SET work_state = ?2, updated_at = ?3 WHERE thread_id = ?1",
        params![row.thread_id, to, row.updated_at],
    )?;
    ev(
        "THREAD.STATE.CHANGED",
        json!({
            "threadId": row.thread_id,
            "parentThreadId": row.parent_thread_id,
            "from": from,
            "to": to,
            "generation": row.generation,
        }),
    )
    .tag("threadId", &row.thread_id)
    .tag_opt("parentThreadId", row.parent_thread_id.as_deref())
    .tag("projectId", &row.project_id)
    .tag_opt("workflowId", row.root_workflow_id.as_deref())
    .emit(tx)?;
    if row.is_child() {
        let agent = row
            .options
            .get("effective_role")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| tamma_providers::roles::recorded_role(Some(&row.role_id)));
        ev(
            "SUBTHREAD.STATUS.CHANGED",
            json!({
                "subThreadId": row.thread_id,
                "projectId": row.project_id,
                "agent": agent,
                "persona": row.role_id,
                "title": row.title,
                "status": desktop_status(to),
                "workState": to,
            }),
        )
        .tag("threadId", &row.thread_id)
        .tag("projectId", &row.project_id)
        .emit(tx)?;
    }
    Ok(())
}

/// Writes a durable child → parent notice and its uniquely keyed wake effect in the caller's
/// transaction (the parent wait boundary and the notice commit together).
pub(crate) fn notify_parent(
    tx: &Transaction<'_>,
    child: &ThreadRow,
    kind: &str,
    payload: Value,
) -> Result<()> {
    let Some(parent) = &child.parent_thread_id else {
        return Ok(());
    };
    tx.execute(
        "INSERT INTO child_notices (parent_thread_id, child_thread_id, kind, payload, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            parent,
            child.thread_id,
            kind,
            serde_json::to_string(&payload)?,
            now()
        ],
    )?;
    let notice_id = tx.last_insert_rowid();
    tx.execute(
        "INSERT OR IGNORE INTO wake_effects (effect_key, parent_thread_id, high_water, state, created_at)
         VALUES (?1, ?2, ?3, 'pending', ?4)",
        params![format!("wake:{parent}:{notice_id}"), parent, notice_id, now()],
    )?;
    ev(
        "THREAD.CHILD.SIGNALLED",
        json!({
            "parentThreadId": parent,
            "childThreadId": child.thread_id,
            "noticeId": notice_id,
            "kind": kind,
        }),
    )
    .tag("threadId", parent)
    .tag("childThreadId", &child.thread_id)
    .tag("projectId", &child.project_id)
    .emit(tx)?;
    Ok(())
}

fn active_children(conn: &Connection, parent: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM threads WHERE parent_thread_id = ?1
           AND work_state NOT IN ('completed', 'failed', 'cancelled')",
        [parent],
        |r| r.get(0),
    )?)
}

fn queued_count(conn: &Connection, thread: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM thread_messages WHERE thread_id = ?1 AND state = 'queued'",
        [thread],
        |r| r.get(0),
    )?)
}

fn next_ordinal(conn: &Connection, thread: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM thread_messages WHERE thread_id = ?1",
        [thread],
        |r| r.get(0),
    )?)
}

/// Appends a message; returns `(message_id, ordinal)`.
pub(crate) fn enqueue(
    tx: &Transaction<'_>,
    row: &ThreadRow,
    mode: &str,
    body: &str,
    state: &str,
) -> Result<(String, i64)> {
    let id = Uuid::now_v7().to_string();
    let ordinal = next_ordinal(tx, &row.thread_id)?;
    tx.execute(
        "INSERT INTO thread_messages (message_id, thread_id, ordinal, mode, body, state, generation, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![id, row.thread_id, ordinal, mode, body, state, row.generation, now()],
    )?;
    Ok((id, ordinal))
}

/// Records a plain-English notice once per thread when Tamma isolates project Claude settings,
/// MCP servers, and plugins (`--setting-sources=user`), naming which files were left off and how
/// to add an MCP server in Tamma's MCP settings.
fn record_project_settings_notice(
    tx: &Transaction<'_>,
    row: &ThreadRow,
    info: &tamma_providers::driver::ProjectSettingsLeftOut,
) -> Result<()> {
    let already: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM thread_messages WHERE thread_id = ?1 AND mode = 'notice' AND sender_kind = 'system' AND (body LIKE '%were left off for this thread%' OR body LIKE '%Claude settings were left out for this thread%'))",
        [&row.thread_id],
        |r| Ok(r.get::<_, i64>(0)? != 0),
    )?;
    if already {
        return Ok(());
    }
    let list = info.files.join(", ");
    let mut text = format!(
        "The project's Claude settings, MCP servers, and plugins were left off for this thread \
         (because of {list}), along with its skills, agents, and commands. Only CLAUDE.md in this \
         folder or above and top-level rules still apply. If you want to use an MCP server here, \
         add it in Tamma's MCP settings."
    );
    if info.has_parent_mcp {
        text.push_str(
            " Servers in a parent folder's .mcp.json may be ones you set up yourself; you can add \
             them in Tamma's MCP settings.",
        );
    }
    if info.has_local_claude_mcp {
        text.push_str(
            " MCP servers you added to Claude Code only for this project were left off too.",
        );
    }
    if info.has_claude_md_imports {
        text.push_str(" Files imported into CLAUDE.md with @ are not loaded.");
    }
    let id = Uuid::now_v7().to_string();
    let ordinal = next_ordinal(tx, &row.thread_id)?;
    tx.execute(
        "INSERT INTO thread_messages (message_id, thread_id, ordinal, mode, body, state, generation, created_at, sender_kind)
         VALUES (?1, ?2, ?3, 'notice', ?4, 'done', ?5, ?6, 'system')",
        params![id, row.thread_id, ordinal, text, row.generation, now()],
    )?;
    ev(
        "THREAD.NOTICE.RECORDED",
        json!({
            "threadId": row.thread_id,
            "projectId": row.project_id,
            "messageId": id,
            "kind": "project_settings_left_out",
            "files": info.files,
            "hasParentMcp": info.has_parent_mcp,
            "hasLocalClaudeMcp": info.has_local_claude_mcp,
            "hasClaudeMdImports": info.has_claude_md_imports,
            "text": text,
        }),
    )
    .tag("threadId", &row.thread_id)
    .tag("projectId", &row.project_id)
    .emit(tx)?;
    Ok(())
}

/// Records a plain-English notice once per thread for each reason when a turn runs without
/// Tamma's command sandbox, naming why and whether the person's autonomy level governs approvals
/// or the tool runs without asking Tamma.
fn record_no_sandbox_notice(
    tx: &Transaction<'_>,
    row: &ThreadRow,
    reason: tamma_providers::sandbox::NoSandboxReason,
    asks_before_actions: bool,
) -> Result<()> {
    let because = match reason {
        tamma_providers::sandbox::NoSandboxReason::UnsupportedOs => {
            "Commands in this thread run without Tamma's command sandbox because this system does \
             not have one."
        }
        tamma_providers::sandbox::NoSandboxReason::StartupFailed => {
            "Commands in this thread run without Tamma's command sandbox because it failed to \
             start."
        }
        tamma_providers::sandbox::NoSandboxReason::ToolUnsupported => {
            "Commands in this thread run without Tamma's command sandbox because this tool does \
             not support it."
        }
        tamma_providers::sandbox::NoSandboxReason::TurnSetupFailed => {
            "Commands in this thread run without Tamma's command sandbox because sandbox setup \
             failed for this turn."
        }
    };
    let approval_note = if asks_before_actions {
        "Your autonomy level decides whether Tamma asks before a command runs."
    } else {
        "This tool does not ask Tamma before running commands."
    };
    let text = format!("{because} {approval_note}");
    let already: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM thread_messages WHERE thread_id = ?1 AND mode = 'notice' AND sender_kind = 'system' AND body = ?2)",
        params![&row.thread_id, text],
        |r| Ok(r.get::<_, i64>(0)? != 0),
    )?;
    if already {
        return Ok(());
    }
    let id = Uuid::now_v7().to_string();
    let ordinal = next_ordinal(tx, &row.thread_id)?;
    tx.execute(
        "INSERT INTO thread_messages (message_id, thread_id, ordinal, mode, body, state, generation, created_at, sender_kind)
         VALUES (?1, ?2, ?3, 'notice', ?4, 'done', ?5, ?6, 'system')",
        params![id, row.thread_id, ordinal, text, row.generation, now()],
    )?;
    ev(
        "THREAD.NOTICE.RECORDED",
        json!({
            "threadId": row.thread_id,
            "projectId": row.project_id,
            "messageId": id,
            "kind": "no_sandbox",
            "reason": reason.code(),
            "asksBeforeActions": asks_before_actions,
            "text": text,
        }),
    )
    .tag("threadId", &row.thread_id)
    .tag("projectId", &row.project_id)
    .emit(tx)?;
    Ok(())
}

/// What a thread does once its queue is empty: a one-shot child completes (or opens its
/// approval gate); everything else idles.
pub(crate) fn settle_drained(tx: &Transaction<'_>, row: &mut ThreadRow) -> Result<()> {
    if is_terminal(&row.work_state) || row.work_state == "waiting_for_approval" {
        return Ok(());
    }
    if active_children(tx, &row.thread_id)? > 0 {
        return set_state(tx, row, "waiting_for_children");
    }
    if queued_count(tx, &row.thread_id)? > 0 {
        return set_state(tx, row, "working");
    }
    if !(row.one_shot && row.turns > 0) {
        return set_state(tx, row, "idle");
    }
    if row.requires_approval {
        let approved: i64 = tx.query_row(
            "SELECT COUNT(*) FROM thread_approvals WHERE thread_id = ?1 AND state = 'approved'",
            [&row.thread_id],
            |r| r.get(0),
        )?;
        if approved == 0 {
            let pending: Option<String> = tx
                .query_row(
                    "SELECT approval_id FROM thread_approvals WHERE thread_id = ?1 AND state = 'pending'",
                    [&row.thread_id],
                    |r| r.get(0),
                )
                .optional()?;
            let approval_id = match pending {
                Some(a) => a,
                None => {
                    let a = Uuid::now_v7().to_string();
                    tx.execute(
                        "INSERT INTO thread_approvals (approval_id, thread_id, question, state, created_at)
                         VALUES (?1, ?2, ?3, 'pending', ?4)",
                        params![a, row.thread_id, format!("Approve the {} output?", row.role_id), now()],
                    )?;
                    a
                }
            };
            set_state(tx, row, "waiting_for_approval")?;
            return notify_parent(
                tx,
                row,
                "approval",
                json!({"approval_id": approval_id, "summary": row.summary}),
            );
        }
    }
    complete(tx, row)
}

fn complete(tx: &Transaction<'_>, row: &mut ThreadRow) -> Result<()> {
    set_state(tx, row, "completed")?;
    let documents: i64 = tx.query_row(
        "SELECT COUNT(*) FROM thread_outputs WHERE thread_id = ?1 AND kind = 'document'",
        [&row.thread_id],
        |r| r.get(0),
    )?;
    notify_parent(
        tx,
        row,
        "completed",
        json!({"summary": row.summary, "documents": documents}),
    )?;
    if let Some(panel) = row.panel_id.clone() {
        crate::delegation::panel_member_settled(tx, &panel, row)?;
    }
    Ok(())
}

/// Stops `row` as failed with `error`: its queued and active messages fail with it. Messages an
/// agent left `pending` for its next turn stay pending: nothing runs the thread again by itself,
/// and they are delivered if a person runs it again.
pub(crate) fn fail(
    tx: &Transaction<'_>,
    row: &mut ThreadRow,
    error: &str,
    code: crate::failure::FailureCode,
) -> Result<()> {
    mark_last_error(row, clip(error, 500), code);
    tx.execute(
        SET_LAST_ERROR,
        params![row.thread_id, row.last_error, code.as_str()],
    )?;
    tx.execute(
        "UPDATE thread_messages SET state = 'failed' WHERE thread_id = ?1 AND state IN ('queued', 'active')",
        [&row.thread_id],
    )?;
    set_state(tx, row, "failed")?;
    notify_parent(tx, row, "failed", json!({"error": row.last_error}))?;
    if let Some(panel) = row.panel_id.clone() {
        crate::delegation::panel_member_settled(tx, &panel, row)?;
    }
    Ok(())
}

/// Saves why the thread stopped (`?1` thread, `?2` prose for this computer, `?3` the closed
/// code for a phone). Written by each caller next to the event it records.
pub(crate) const SET_LAST_ERROR: &str =
    "UPDATE threads SET last_error = ?2, last_error_code = ?3 WHERE thread_id = ?1";

/// Why the thread stopped, on the row: then save it with [`SET_LAST_ERROR`].
fn mark_last_error(row: &mut ThreadRow, error: String, code: crate::failure::FailureCode) {
    row.last_error = Some(error);
    row.last_error_code = Some(code);
}

// ------------------------------------------------------------------ params

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateParams {
    title: String,
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    repo_path: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    autonomy: Option<u8>,
    #[serde(default)]
    command_id: Option<String>,
    /// `worktree`: the thread works in its own new checkout from `base_ref`.
    #[serde(default)]
    workspace_mode: Option<String>,
    #[serde(default)]
    base_ref: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdParams {
    thread_id: String,
    #[serde(default)]
    agent_token: Option<crate::messaging::AgentToken>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    root_thread_id: Option<String>,
    #[serde(default)]
    work_state: Option<String>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    agent_token: Option<crate::messaging::AgentToken>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageParams {
    context: Option<tamma_providers::handoff::SuppliedContext>,
    agent_token: Option<crate::messaging::AgentToken>,
    thread_id: String,
    text: String,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    mentions_orc: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InterruptParams {
    thread_id: String,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RespondParams {
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    approval_id: Option<String>,
    decision: String,
    #[serde(default)]
    response: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelParams {
    thread_id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeParams {
    thread_id: String,
}

const MAX_TEXT: usize = 32 * 1024;

fn bounded_text(s: &str) -> Result<String> {
    let t = s.trim();
    if t.is_empty() || t.len() > MAX_TEXT {
        return Err(ThreadsError::invalid(format!(
            "text must be 1-{MAX_TEXT} bytes"
        )));
    }
    Ok(t.to_owned())
}

pub(crate) fn with_supplied_context(
    text: String,
    context: Option<tamma_providers::handoff::SuppliedContext>,
) -> String {
    match context {
        Some(context) => format!("{text}\n\n{}", context.framed()),
        None => text,
    }
}

fn valid_project_id(s: &str) -> Result<()> {
    if s.is_empty() || s.len() > 128 || s.chars().any(char::is_control) {
        return Err(ThreadsError::invalid(
            "project_id must be 1-128 printable characters",
        ));
    }
    Ok(())
}

impl Threads {
    /// Resolves the live catalog for a repository (or the global catalog).
    pub(crate) fn resolve_for(&self, repo: Option<&str>) -> Result<Resolved> {
        self.read(|conn| self.resolve_for_conn(conn, repo))
    }
    pub(crate) fn resolve_for_conn(
        &self,
        conn: &Connection,
        repo: Option<&str>,
    ) -> Result<Resolved> {
        let key = crate::catalog::project_key(repo.map(Path::new));
        let runtime = crate::catalog::runtime_overrides(conn, &key)?;
        self.resolve_with(repo, runtime)
    }

    /// The config for `repo` with the runtime overrides `runtime` (read by the caller): reads
    /// the layers' files, so callers keep it out of a transaction where they can.
    pub(crate) fn resolve_with(
        &self,
        repo: Option<&str>,
        runtime: Vec<(String, Value)>,
    ) -> Result<Resolved> {
        let repo_root = repo.map(PathBuf::from);
        let resolved = config::resolve(&config::Inputs {
            global_dir: self.cfg.global_dir.clone(),
            repo_root,
            local_candidate: None,
            runtime,
        });
        // Fail closed: a layer that tries to weaken a governance floor blocks admission until
        // it is fixed (the merged floors stay intact either way).
        let floors: Vec<Value> = resolved
            .errors()
            .iter()
            .filter(|d| d.code == codes::CONFIG_FLOOR || d.code == codes::CONFIG_SECRET)
            .map(|d| json!({"code": d.code, "path": d.path, "layer": d.layer}))
            .collect();
        if !floors.is_empty() {
            return Err(ThreadsError::conflict(
                codes::CONFIG_FLOOR,
                "the effective config violates a governance floor; fix it before launching work",
            )
            .with_detail(json!({"diagnostics": floors})));
        }
        Ok(resolved)
    }

    // -------------------------------------------------------------- create / read

    pub(crate) fn thread_create(&self, raw: Value, _principal: &str) -> Result<Value> {
        let normalized = raw.clone();
        let p: CreateParams = parse(raw)?;
        let title = bounded_text(&p.title)?;
        let project = p.project_id.clone().unwrap_or_else(|| "default".into());
        valid_project_id(&project)?;
        let kind = p.kind.clone().unwrap_or_else(|| "interactive".into());
        if !matches!(kind.as_str(), "interactive" | "scheduled" | "workflow") {
            return Err(ThreadsError::invalid(
                "kind must be interactive, scheduled or workflow",
            ));
        }
        let repo = match &p.repo_path {
            Some(r) => Some(
                canonical_dir(r, "repo_path")?
                    .to_string_lossy()
                    .into_owned(),
            ),
            None => self.project_path(&project)?,
        };
        let resolved = self.resolve_for(repo.as_deref())?;
        let role_raw = p.role.clone().unwrap_or_else(|| "orchestrator".into());
        let role = resolved.role_id(&role_raw).ok_or_else(|| {
            ThreadsError::invalid(format!(
                "role `{}` is not defined in the catalog",
                clip(&role_raw, 64)
            ))
        })?;
        let autonomy = p.autonomy.unwrap_or_else(|| resolved.autonomy());
        if autonomy < resolved.min_autonomy() || autonomy > 100 {
            return Err(ThreadsError::invalid_coded(
                codes::AUTONOMY_FLOOR,
                format!("autonomy must be {}-100", resolved.min_autonomy()),
            ));
        }
        let id = Uuid::now_v7().to_string();
        let task = p.task.clone().unwrap_or_else(|| title.clone());
        // No explicit choice: the project's thread mode decides. `worktree` (the default) gives
        // the thread its own managed checkout, from the fetched remote default when no base was
        // asked for; `local` works in the project folder. The project's own thread (`orch`)
        // works in the project's orch worktree. A thread that cannot have its checkout is
        // refused, never sent to the project folder. A project folder without Git has no
        // checkouts, so it works like `local`.
        let local = repo.as_deref().is_some_and(|r| {
            self.thread_mode_is_local(std::path::Path::new(r)) || self.without_git(r)
        });
        let ws_mode = match (p.workspace_mode.as_deref(), &repo) {
            (Some("worktree"), None) => {
                return Err(ThreadsError::invalid(
                    "a worktree needs a project folder and the workspace service",
                ))
            }
            (None | Some("orch"), Some(_)) if local => "shared",
            (None | Some("worktree") | Some("orch"), Some(r)) => {
                if let Some(why) = self.checkout_blocker(r) {
                    return Err(ThreadsError::conflict(codes::WORKSPACE, why));
                }
                if p.workspace_mode.as_deref() == Some("orch") {
                    "orch"
                } else {
                    "worktree"
                }
            }
            (Some("shared"), Some(_)) => "shared",
            (None | Some("orch"), None) => "scratch",
            _ => {
                return Err(ThreadsError::invalid(
                    "workspace_mode must be worktree or shared",
                ))
            }
        };
        let ws_state = if matches!(ws_mode, "worktree" | "orch") {
            "pending"
        } else {
            "ready"
        };
        let base_ref = match p.base_ref.as_deref().map(str::trim) {
            Some(b) if b.is_empty() || b.starts_with('-') || b.chars().any(char::is_whitespace) => {
                return Err(ThreadsError::invalid("base_ref is not a git ref"))
            }
            Some(b) if ws_mode == "worktree" => Some(b.to_owned()),
            _ => None,
        };
        let effective_role = crate::delegation::effective_role_of(&resolved, &role);
        let init_options = json!({"effective_role": effective_role}).to_string();
        let out = self.tx(|tx| {
            let receipt = match &p.command_id {
                Some(cid) => Some((cid.clone(), receipt_lookup(tx, "thread.create", cid, &normalized)?)),
                None => None,
            };
            if let Some((_, (_, Some(prev)))) = &receipt {
                return Ok(prev.clone());
            }
            let ts = now();
            tx.execute(
                &format!("INSERT INTO threads ({THREAD_COLS}) VALUES (?1, NULL, ?1, NULL, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL, ?13, ?7, ?11, ?8, ?12, NULL, NULL, NULL, 'idle', ?9, 0, 1, 0, 0, 0, NULL, NULL, NULL, NULL, 0, 0, NULL, NULL, ?10, ?10, NULL)"),
                params![id, project, kind, role, title, task, ws_mode, repo, i64::from(autonomy), ts, ws_state, base_ref, init_options],
            )?;
            ev(
                "THREAD.CREATE.COMMITTED",
                json!({
                    "threadId": id,
                    "rootThreadId": id,
                    "projectId": project,
                    "kind": kind,
                    "role": effective_role,
                    "persona": role,
                    "title": title,
                    "workspaceMode": ws_mode,
                    "autonomy": autonomy,
                    "depth": 0,
                }),
            )
            .tag("threadId", &id)
            .tag("projectId", &project)
            .emit(tx)?;
            let row = load_thread(tx, &id)?;
            let response = row.view();
            if let Some((cid, (d, None))) = &receipt {
                receipt_store(tx, "thread.create", cid, d, &response)?;
            }
            Ok(response)
        })?;
        // An agent working in the person's own checkout: its hook setup as it is now.
        if let (Some("shared"), Some(created), Some(repo)) = (
            out["workspace_mode"].as_str(),
            out["thread_id"].as_str(),
            repo.as_deref(),
        ) {
            self.record_hook_baseline(created, std::path::Path::new(repo), None);
        }
        // The checkout is a side effect after the row committed (a restart retries it).
        match (out["workspace_mode"].as_str(), out["thread_id"].as_str()) {
            (Some("worktree"), Some(created)) => self.checkout(created),
            (Some("orch"), Some(created)) => self.attach_orch(created)?,
            _ => return Ok(out),
        }
        let created = out["thread_id"].as_str().unwrap_or_default();
        self.read(|c| load_thread(c, created)).map(|r| r.view())
    }

    /// Points the project's own thread at the project's orch worktree (made when missing).
    /// Attached once: a replay or a later call does nothing (and fetches nothing) while the
    /// thread already has its path. A failure marks it failed; its next use tries again.
    pub(crate) fn attach_orch(&self, thread_id: &str) -> Result<()> {
        let row = self.read(|c| load_thread(c, thread_id))?;
        let (Some(repo), "orch", None) = (
            row.repo_path.as_deref(),
            row.workspace_mode.as_str(),
            &row.worktree_path,
        ) else {
            return Ok(());
        };
        let held = tamma_workflows::orc::workdir::acquire(
            self.cfg.workspace.as_deref(),
            &row.project_id,
            std::path::Path::new(repo),
        );
        let path = held.path.as_ref().map(|p| p.to_string_lossy().into_owned());
        self.tx(|tx| {
            tx.execute(
                "UPDATE threads SET worktree_path = ?2, workspace_state = ?3, updated_at = ?4 WHERE thread_id = ?1",
                params![
                    thread_id,
                    path,
                    if path.is_some() { "ready" } else { "failed" },
                    now()
                ],
            )?;
            Ok(())
        })?;
        if let Some(path) = &path {
            self.record_hook_baseline(
                thread_id,
                std::path::Path::new(path),
                Some(std::path::Path::new(repo)),
            );
        }
        Ok(())
    }

    /// One thread's view, or `None` when there is no such thread.
    pub fn thread_view(&self, id: &str) -> Result<Option<Value>> {
        self.read(|c| {
            Ok(c.query_row(
                &format!("SELECT {THREAD_COLS} FROM threads WHERE thread_id = ?1"),
                [id],
                ThreadRow::from_row,
            )
            .optional()?
            .map(|r| r.view()))
        })
    }

    /// The project's own thread: its oldest top-level thread (the project chat).
    pub fn project_thread(&self, project: &str) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT thread_id FROM threads WHERE project_id = ?1 AND parent_thread_id IS NULL
                 ORDER BY created_at, thread_id LIMIT 1",
                [project],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// The most recently registered root with a repository for this project.
    pub fn project_repository(&self, project: &str) -> Result<Option<(String, String)>> {
        self.read(|c| Ok(c.query_row(
            "SELECT title, repo_path FROM threads WHERE project_id = ?1 AND parent_thread_id IS NULL AND repo_path IS NOT NULL ORDER BY created_at DESC, thread_id DESC LIMIT 1",
            [project], |r| Ok((r.get(0)?, r.get(1)?))
        ).optional()?))
    }

    pub(crate) fn thread_list(&self, raw: Value) -> Result<Value> {
        let p: ListParams = parse(raw)?;
        let limit = i64::from(p.limit.unwrap_or(200).clamp(1, 1000));
        self.read(|c| {
            let caller_project = crate::messaging::caller_project(c, p.agent_token.as_ref())?;
            let effective_project = if let Some(project_id) = caller_project {
                if p.project_id
                    .as_deref()
                    .is_some_and(|claimed| claimed != project_id)
                {
                    return Err(ThreadsError::denied(
                        "agents can only list threads in their own project",
                    ));
                }
                Some(project_id)
            } else {
                p.project_id
            };
            let mut stmt = c.prepare(&format!(
                "SELECT {THREAD_COLS} FROM threads
                 WHERE (?1 IS NULL OR project_id = ?1)
                   AND (?2 IS NULL OR root_thread_id = ?2)
                   AND (?3 IS NULL OR work_state = ?3)
                 ORDER BY created_at, thread_id LIMIT ?4"
            ))?;
            let rows = stmt
                .query_map(
                    params![effective_project, p.root_thread_id, p.work_state, limit],
                    ThreadRow::from_row,
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let views = rows
                .iter()
                .map(|r| {
                    let mut v = r.view();
                    v["waiting_on"] = json!(limits_waiting_on(c, r)?);
                    Ok(v)
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(json!({"threads": views}))
        })
    }

    pub(crate) fn thread_get(&self, raw: Value) -> Result<Value> {
        let p: IdParams = parse(raw)?;
        self.read(|c| {
            let caller_project = crate::messaging::caller_project(c, p.agent_token.as_ref())?;
            if let Some(ref project_id) = caller_project {
                let row = load_thread(c, &p.thread_id)?;
                if row.project_id != *project_id {
                    return Err(ThreadsError::denied(
                        "agents can only read threads in their own project",
                    ));
                }
            }
            thread_detail(c, &p.thread_id)
        })
    }

    pub(crate) fn thread_tree(&self, raw: Value) -> Result<Value> {
        let p: IdParams = parse(raw)?;
        self.read(|c| {
            let caller_project = crate::messaging::caller_project(c, p.agent_token.as_ref())?;
            let start = load_thread(c, &p.thread_id)?;
            if let Some(ref project_id) = caller_project {
                if start.project_id != *project_id {
                    return Err(ThreadsError::denied(
                        "agents can only read threads in their own project",
                    ));
                }
            }
            let root = if start.root_thread_id == start.thread_id {
                start
            } else {
                load_thread(c, &start.root_thread_id)?
            };
            if let Some(ref project_id) = caller_project {
                if root.project_id != *project_id {
                    return Err(ThreadsError::denied(
                        "agents can only read threads in their own project",
                    ));
                }
            }
            let (root_node, count) = tree_node(c, &root, 0, caller_project.as_deref())?;
            Ok(json!({"root": root_node, "threads": count}))
        })
    }

    /// Returns tree nodes (and total thread count) for top-level durable threads linked to
    /// `workflow_id` via `root_workflow_id`. When `caller_project` is `Some`, every returned
    /// root and descendant is restricted to that project (cross-project nodes are pruned).
    pub fn workflow_linked_trees(
        &self,
        workflow_id: &str,
        caller_project: Option<&str>,
    ) -> Result<(Vec<Value>, i64)> {
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {THREAD_COLS} FROM threads
                 WHERE root_workflow_id = ?1
                   AND (?2 IS NULL OR project_id = ?2)
                   AND (parent_thread_id IS NULL
                        OR parent_thread_id NOT IN (
                            SELECT thread_id FROM threads
                            WHERE root_workflow_id = ?1
                              AND (?2 IS NULL OR project_id = ?2)
                        ))
                 ORDER BY created_at, thread_id"
            ))?;
            let roots = stmt
                .query_map(params![workflow_id, caller_project], ThreadRow::from_row)?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let mut nodes = Vec::with_capacity(roots.len());
            let mut total = 0i64;
            for row in &roots {
                let (n, count) = tree_node(c, row, 1, caller_project)?;
                nodes.push(n);
                total += count;
            }
            Ok((nodes, total))
        })
    }

    // -------------------------------------------------------------- message modes

    /// Remote deliveries may be replayed after daemon restart. Commit the domain effect and
    /// its device-scoped receipt in the same thread database transaction.
    pub fn remote_delivery(
        &self,
        method: &str,
        principal: &str,
        command_id: &str,
        raw: Value,
    ) -> Result<Value> {
        let scope = format!("{principal}/{method}");
        let receipt = Some((scope.as_str(), command_id, &raw));
        match method {
            "thread.send" => self.deliver_message(parse(raw.clone())?, None, receipt),
            "thread.steer" => self.deliver_message(parse(raw.clone())?, Some("steer"), receipt),
            "thread.interrupt" => {
                let params: InterruptParams = parse(raw.clone())?;
                let text = params.text.as_deref().map(bounded_text).transpose()?;
                self.interrupt(&params.thread_id, text, "interrupt", receipt)
            }
            _ => Err(ThreadsError::invalid("unknown delivery method")),
        }
    }

    fn delivery_tx(
        &self,
        receipt: Option<(&str, &str, &Value)>,
        apply: impl FnOnce(&Transaction<'_>) -> Result<Value>,
    ) -> Result<Value> {
        self.tx(|tx| {
            let Some((scope, id, params)) = receipt else {
                return apply(tx);
            };
            let (digest, prior) = receipt_lookup(tx, scope, id, params)?;
            if let Some(value) = prior {
                return Ok(value);
            }
            let value = apply(tx)?;
            receipt_store(tx, scope, id, &digest, &value)?;
            Ok(value)
        })
    }

    pub(crate) fn thread_queue(&self, raw: Value) -> Result<Value> {
        self.deliver_message(parse(raw)?, Some("queue"), None)
    }
    pub(crate) fn thread_steer(&self, raw: Value) -> Result<Value> {
        self.deliver_message(parse(raw)?, Some("steer"), None)
    }
    pub(crate) fn thread_send(&self, raw: Value) -> Result<Value> {
        self.deliver_message(parse(raw)?, None, None)
    }

    fn deliver_message(
        &self,
        p: MessageParams,
        force: Option<&str>,
        receipt: Option<(&str, &str, &Value)>,
    ) -> Result<Value> {
        let text = with_supplied_context(bounded_text(&p.text)?, p.context);
        let requested = force.or(p.mode.as_deref()).unwrap_or("auto");
        if p.agent_token.is_some() && p.mode.as_deref() == Some("restart") {
            return Err(ThreadsError::invalid("agents cannot restart threads"));
        }
        let running = self
            .driving
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&p.thread_id);
        // A message that would start a turn for a kind of work nobody ranked is refused now,
        // not later from the turn. A restart always starts one; a message into a running turn
        // starts nothing new.
        if requested == "restart" || !running {
            let row = self.read(|c| load_thread(c, &p.thread_id))?;
            let resolved = self.resolve_for(row.repo_path.as_deref())?;
            self.cfg.providers.ready(
                &crate::delegation::routing_role_of(&resolved, &row.role_id),
                &row.project_id,
            )?;
        }
        if requested == "restart" {
            return self.interrupt(&p.thread_id, Some(text), "restart", receipt);
        }
        // What agent messaging is for the sender, worked out before the transaction.
        let view = self.sender_view(p.agent_token.as_ref())?;
        let mut acknowledgement = None;
        let mut out = self.delivery_tx(receipt, |tx| {
            let mut row = load_thread(tx, &p.thread_id)?;
            let sender = self.message_sender(tx, p.agent_token.as_ref(), &row, view.as_ref())?;
            guard_live(&row)?;
            let mode = match requested {
                "auto" if row.work_state == "working" => "steer",
                "auto" => "queue",
                explicit => explicit,
            };
            match mode {
                "steer" => {
                    let out = Self::apply_steer(
                        tx,
                        &row,
                        &text,
                        &sender,
                        running,
                        p.mentions_orc.unwrap_or(false),
                    )?;
                    if let Some(channel) = self
                        .steer_channels
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get(&p.thread_id)
                    {
                        // The consumer verifies the committed row under the connection mutex.
                        if let Some(id) = out["message_id"].as_str() {
                            let (ack, rx) = std::sync::mpsc::channel();
                            if channel.send((id.to_owned(), ack)).is_ok() {
                                acknowledgement = Some(rx);
                            }
                        }
                    }
                    Ok(out)
                }
                "queue" => Self::apply_queue(tx, &mut row, &text, &sender),
                _ => Err(ThreadsError::invalid(
                    "mode must be auto, queue, steer or restart",
                )),
            }
        })?;
        if let Some(rx) = acknowledgement {
            out["delivered"] = json!(rx
                .recv_timeout(std::time::Duration::from_millis(350))
                .is_ok());
        }
        if requested == "auto" {
            out["requested_mode"] = json!("auto");
        }
        // A steer joins the next turn. When nothing is driving the thread, start that turn, so
        // the message is never left waiting for a drive that is not coming.
        if out["mode"] == "queue" || (out["mode"] == "steer" && !running) {
            self.kick(&p.thread_id);
        }
        Ok(out)
    }

    fn apply_queue(
        tx: &Transaction<'_>,
        row: &mut ThreadRow,
        text: &str,
        sender: &crate::messaging::Sender,
    ) -> Result<Value> {
        let (message_id, ordinal) = enqueue(tx, row, "queue", text, "queued")?;
        sender.record(tx, row, &message_id, "queue")?;
        let ahead = queued_count(tx, &row.thread_id)? - 1;
        ev(
                "THREAD.MESSAGE.QUEUED",
                json!({"threadId": row.thread_id, "messageId": message_id, "ordinal": ordinal, "mode": "queue", "ahead": ahead, "text":sender.thread_id.as_ref().map(|_|clip(text,32768)), "senderThreadTitle":sender.title,"senderAttemptId":sender.attempt,"senderKind":sender.kind(), "senderThreadId":sender.thread_id,"hop":sender.hop}),
            )
            .tag("threadId", &row.thread_id)
            .tag("projectId", &row.project_id)
            .emit(tx)?;
        if row.work_state == "idle" {
            set_state(tx, row, "working")?;
        }
        Ok(json!({
            "thread_id": row.thread_id,
            "mode": "queue",
            "outcome": "queued",
            "message_id": message_id,
            "ordinal": ordinal,
            "ahead": ahead,
            "work_state": row.work_state,
        }))
    }

    fn apply_steer(
        tx: &Transaction<'_>,
        row: &ThreadRow,
        text: &str,
        sender: &crate::messaging::Sender,
        running: bool,
        mentions_orc: bool,
    ) -> Result<Value> {
        if row.work_state != "working" {
            return Err(ThreadsError::conflict(
                    codes::STEER_UNSUPPORTED,
                    format!(
                        "steer acts on a running turn; the thread is `{}` (use queue to start new work)",
                        row.work_state
                    ),
                ));
        }
        let delivery = if running { "mid_turn" } else { "next_boundary" };
        let (steer_id, ordinal) = enqueue(tx, row, "steer", text, "pending")?;
        sender.record(tx, row, &steer_id, "steer")?;
        ev(
                "THREAD.STEER.APPLIED",
                json!({"threadId": row.thread_id, "steerId": steer_id, "ordinal": ordinal, "delivery": delivery, "text":sender.thread_id.as_ref().map(|_|clip(text,32768)), "senderThreadTitle":sender.title,"senderAttemptId":sender.attempt,"senderKind":sender.kind(), "senderThreadId":sender.thread_id,"hop":sender.hop}),
            )
            .tag("threadId", &row.thread_id)
            .emit(tx)?;
        let text = crate::messaging::wrap_body(tx, &steer_id, &clip(text, MAX_TEXT))?;
        let mut mirrored = false;
        if let Some(parent) = &row.parent_thread_id {
            tx.execute(
                    "INSERT INTO thread_context (thread_id, kind, source_thread_id, payload, created_at)
                     VALUES (?1, 'steer_mirror', ?2, ?3, ?4)",
                    params![
                        parent,
                        row.thread_id,
                        serde_json::to_string(&json!({"steer_id": steer_id, "text": text, "mentions_orc": mentions_orc, "sender_kind":sender.kind()}))?,
                        now()
                    ],
                )?;
            mirrored = true;
            ev(
                "SUBTHREAD.STEER.SUBMITTED",
                json!({
                    "subThreadId": row.thread_id,
                    "projectId": row.project_id,
                    "text": text,
                    "mentionsOrc": mentions_orc,
                    "orcTokens": 0,
                    "steerEventId": steer_id,
                }),
            )
            .tag("threadId", &row.thread_id)
            .tag("projectId", &row.project_id)
            .emit(tx)?;
            ev(
                "THREAD.INTERVENTION.MIRRORED",
                json!({
                    "threadId": row.thread_id,
                    "parentThreadId": parent,
                    "steerId": steer_id,
                    "silent": !mentions_orc,
                    "orcTurns": 0,
                    "orcTokens": 0,
                }),
            )
            .tag("threadId", parent)
            .tag("childThreadId", &row.thread_id)
            .emit(tx)?;
        }
        Ok(json!({
            "thread_id": row.thread_id,
            "mode": "steer",
            "outcome": "steered",
            "delivery": delivery,
            "steer_id": steer_id, "message_id":steer_id, "work_state":row.work_state,
            "mirrored_to_parent": mirrored,
            "parent_turns": 0,
            "parent_tokens": 0,
        }))
    }

    pub(crate) fn thread_interrupt(&self, raw: Value) -> Result<Value> {
        let p: InterruptParams = parse(raw)?;
        let text = match &p.text {
            Some(t) => Some(bounded_text(t)?),
            None => None,
        };
        self.interrupt(&p.thread_id, text, "interrupt", None)
    }

    /// Seals the active attempt (`superseded`), bumps the generation so a late result is
    /// fenced, and resumes from the head of the queue with the revised instruction.
    fn interrupt(
        &self,
        thread_id: &str,
        text: Option<String>,
        mode_reported: &str,
        receipt: Option<(&str, &str, &Value)>,
    ) -> Result<Value> {
        let mut cancel_target: Option<(String, String, bool)> = None;
        let out = self.delivery_tx(receipt, |tx| {
            let mut row = load_thread(tx, thread_id)?;
            guard_live(&row)?;
            cancel_target = Some((
                row.project_id.clone(),
                row.thread_id.clone(),
                row.parent_thread_id.is_none(),
            ));
            row.generation += 1;
            tx.execute(
                "UPDATE threads SET generation = ?2, updated_at = ?3 WHERE thread_id = ?1",
                params![row.thread_id, row.generation, now()],
            )?;
            let superseded: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT attempt_id, message_id FROM thread_attempts WHERE thread_id = ?1 AND state = 'running'",
                )?;
                let rows = stmt
                    .query_map([&row.thread_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            for (attempt, message) in &superseded {
                tx.execute(
                    "UPDATE thread_attempts SET state = 'superseded', finished_at = ?2 WHERE attempt_id = ?1",
                    params![attempt, now()],
                )?;
                let state = if text.is_some() { "superseded" } else { "queued" };
                tx.execute(
                    "UPDATE thread_messages SET state = ?2, attempt_id = NULL WHERE message_id = ?1",
                    params![message, state],
                )?;
            }
            let mut message_id = None;
            if let Some(t) = &text {
                let (id, _) = enqueue(tx, &row, "restart", t, "queued")?;
                tx.execute(
                    "UPDATE thread_messages SET generation = ?2 WHERE message_id = ?1",
                    params![id, row.generation],
                )?;
                message_id = Some(id);
            }
            ev(
                "THREAD.ATTEMPT.SUPERSEDED",
                json!({
                    "threadId": row.thread_id,
                    "generation": row.generation,
                    "supersededAttempts": superseded.len(),
                    "revised": text.is_some(),
                }),
            )
            .tag("threadId", &row.thread_id)
            .emit(tx)?;
            if queued_count(tx, &row.thread_id)? > 0 && row.work_state == "idle" {
                set_state(tx, &mut row, "working")?;
            }
            Ok(json!({
                "thread_id": row.thread_id,
                "mode": mode_reported,
                "outcome": "restarted",
                "generation": row.generation,
                "superseded_attempts": superseded.len(),
                "message_id": message_id,
            }))
        })?;
        // Only cancel live turns when a fresh interrupt committed (not on a duplicate receipt
        // replay), and BEFORE kicking any replacement generation.
        if let Some((project_id, tid, is_root)) = cancel_target {
            self.cfg
                .providers
                .cancel_thread_turns(&project_id, &tid, is_root);
        }
        self.kick(thread_id);
        Ok(out)
    }

    // -------------------------------------------------------------- approvals

    pub(crate) fn thread_respond(&self, raw: Value, principal: &str) -> Result<Value> {
        // Only the person answers an approval, whoever calls in-process: IPC governance alone
        // doesn't cover callers inside the daemon.
        if tamma_workflows::is_agent_principal(principal) {
            return Err(ThreadsError::invalid(
                "Only the person can answer an approval.",
            ));
        }
        let normalized = raw.clone();
        let answered_by = "person";
        let on_device = self.device_of(principal);
        let p: RespondParams = parse(raw)?;
        if !matches!(p.decision.as_str(), "approve" | "reject") {
            return Err(ThreadsError::invalid("decision must be approve or reject"));
        }
        let mut kick = None;
        let out = self.tx(|tx| {
            let receipt = match &p.command_id {
                Some(cid) => Some((cid.clone(), receipt_lookup(tx, "thread.respond", cid, &normalized)?)),
                None => None,
            };
            if let Some((_, (_, Some(prev)))) = &receipt {
                return Ok(prev.clone());
            }
            let approval: Option<(String, String, String)> = match (&p.approval_id, &p.thread_id) {
                (Some(a), _) => tx
                    .query_row(
                        "SELECT approval_id, thread_id, state FROM thread_approvals WHERE approval_id = ?1",
                        [a],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?,
                (None, Some(t)) => tx
                    .query_row(
                        "SELECT approval_id, thread_id, state FROM thread_approvals WHERE thread_id = ?1
                         ORDER BY created_at DESC LIMIT 1",
                        [t],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?,
                (None, None) => return Err(ThreadsError::invalid("approval_id or thread_id is required")),
            };
            let Some((approval_id, thread_id, state)) = approval else {
                return Err(ThreadsError::not_found("no approval matches"));
            };
            if state != "pending" {
                return Err(ThreadsError::conflict(
                    codes::APPROVAL_STATE,
                    format!("approval is already `{state}` (first response wins)"),
                ));
            }
            let mut row = load_thread(tx, &thread_id)?;
            let resolved = if p.decision == "approve" { "approved" } else { "rejected" };
            tx.execute(
                "UPDATE thread_approvals SET state = ?2, response = ?3, resolved_at = ?4,
                    answered_by = ?5, answered_on_device_id = ?6 WHERE approval_id = ?1",
                params![
                    approval_id,
                    resolved,
                    p.response.as_deref().map(|r| clip(r, 2000)),
                    now(),
                    answered_by,
                    on_device
                ],
            )?;
            ev(
                "THREAD.APPROVAL.RESOLVED",
                json!({"threadId": thread_id, "approvalId": approval_id, "decision": resolved,
                       "answeredBy": answered_by, "answeredOnDeviceId": on_device}),
            )
            .tag("threadId", &thread_id)
            .tag("projectId", &row.project_id)
            .emit(tx)?;
            match (resolved, &p.response) {
                ("approved", _) => {
                    row.work_state = "working".into();
                    tx.execute(
                        "UPDATE threads SET work_state = 'working' WHERE thread_id = ?1",
                        [&thread_id],
                    )?;
                    complete(tx, &mut row)?;
                }
                (_, Some(feedback)) => {
                    let text = bounded_text(feedback)?;
                    enqueue(tx, &row, "queue", &format!("Revision requested: {text}"), "queued")?;
                    set_state(tx, &mut row, "working")?;
                    kick = Some(thread_id.clone());
                }
                _ => fail(tx, &mut row, "rejected by reviewer", crate::failure::FailureCode::ReviewRejected)?,
            }
            let response = json!({"approval_id": approval_id, "thread_id": thread_id, "decision": resolved, "work_state": row.work_state});
            if let Some((cid, (d, None))) = &receipt {
                receipt_store(tx, "thread.respond", cid, d, &response)?;
            }
            Ok(response)
        })?;
        if let Some(tid) = out["thread_id"].as_str() {
            if out["work_state"].as_str().is_some_and(is_terminal) {
                self.cleanup_shared_scratch_if_terminal(tid);
            }
        }
        self.process_wakes()?;
        if let Some(t) = kick {
            self.kick(&t);
        }
        Ok(out)
    }

    // -------------------------------------------------------------- wakes

    /// Delivers every pending parent wake (coalesced per parent). Returns how many parents
    /// were woken.
    pub fn process_wakes(&self) -> Result<usize> {
        if self.faults().hit("wake.before_process") {
            return Ok(0);
        }
        let parents: Vec<String> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT DISTINCT parent_thread_id FROM wake_effects WHERE state = 'pending' ORDER BY parent_thread_id",
            )?;
            let rows = stmt
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<String>, _>>()?;
            Ok(rows)
        })?;
        let mut woken = 0;
        let mut kicks = Vec::new();
        let mut terminal_shared: Vec<(String, Option<String>)> = Vec::new();
        for parent in parents {
            let outcome = self.tx(|tx| {
                let high: i64 = tx.query_row(
                    "SELECT COALESCE(MAX(high_water), 0) FROM wake_effects WHERE parent_thread_id = ?1 AND state = 'pending'",
                    [&parent],
                    |r| r.get(0),
                )?;
                let notices: Vec<(i64, String, String, String)> = {
                    let mut stmt = tx.prepare(
                        "SELECT notice_id, child_thread_id, kind, payload FROM child_notices
                         WHERE parent_thread_id = ?1 AND consumed_at IS NULL AND notice_id <= ?2 ORDER BY notice_id",
                    )?;
                    let rows = stmt
                        .query_map(params![parent, high], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                        .collect::<std::result::Result<Vec<_>, _>>()?;
                    rows
                };
                let ts = now();
                tx.execute(
                    "UPDATE child_notices SET consumed_at = ?3 WHERE parent_thread_id = ?1 AND consumed_at IS NULL AND notice_id <= ?2",
                    params![parent, high, ts],
                )?;
                tx.execute(
                    "UPDATE wake_effects SET state = 'settled', settled_at = ?3 WHERE parent_thread_id = ?1 AND state = 'pending' AND high_water <= ?2",
                    params![parent, high, ts],
                )?;
                let Ok(mut row) = load_thread(tx, &parent) else {
                    return Ok(None);
                };
                for (notice_id, child, kind, payload) in &notices {
                    tx.execute(
                        "INSERT INTO thread_context (thread_id, kind, source_thread_id, payload, created_at)
                         VALUES (?1, 'child_notice', ?2, ?3, ?4)",
                        params![parent, child, json!({"notice_id": notice_id, "kind": kind, "payload": serde_json::from_str::<Value>(payload).unwrap_or(Value::Null)}).to_string(), ts],
                    )?;
                }
                let remaining = active_children(tx, &parent)?;
                ev(
                    "THREAD.PARENT.WOKEN",
                    json!({
                        "threadId": parent,
                        "highWater": high,
                        "notices": notices.iter().map(|(id, child, kind, _)| json!({"noticeId": id, "childThreadId": child, "kind": kind})).collect::<Vec<_>>(),
                        "remainingChildren": remaining,
                    }),
                )
                .tag("threadId", &parent)
                .tag("projectId", &row.project_id)
                .emit(tx)?;
                let mut kick = None;
                let mut finished_shared = None;
                if row.work_state == "waiting_for_children" && remaining == 0 {
                    settle_drained(tx, &mut row)?;
                    if row.work_state == "working" {
                        kick = Some(parent.clone());
                    } else if row.workspace_mode == "shared" && is_terminal(&row.work_state) {
                        finished_shared = Some((parent.clone(), row.worktree_path.clone()));
                    }
                }
                Ok(Some((kick, finished_shared)))
            })?;
            if let Some((k, finished_shared)) = outcome {
                woken += 1;
                if let Some(t) = k {
                    kicks.push(t);
                }
                if let Some(pair) = finished_shared {
                    terminal_shared.push(pair);
                }
            }
        }
        for (tid, wt_path) in terminal_shared {
            self.remove_shared_scratch(&tid, wt_path.as_deref());
        }
        // Carrying on once the children finish is work nobody asked for at that moment: it
        // waits until the automation tutorial is finished (a message from the person runs it).
        let automation_on = !self.cfg.auto_drive || self.cfg.governance.automation_on();
        for t in kicks {
            if !automation_on {
                self.park_for_tutorial(&t)?;
                continue;
            }
            self.kick(&t);
        }
        Ok(woken)
    }

    // -------------------------------------------------------------- waiting on limits

    /// Re-drives threads whose last turn waited only on account limits (the suspension names
    /// the accounts it waits on), once `ready` says one of those accounts can run again — the
    /// hub's answer after its re-check. Waits that need a person (sign-in, budget, approval,
    /// role rules) never resume here. Before resuming, the thread's governance is checked again:
    /// a floor, policy or autonomy change while it waited keeps it parked and says why (once).
    /// Returns the threads resumed.
    pub fn resume_waiting(&self, ready: &dyn Fn(&[String]) -> bool) -> Result<Vec<String>> {
        let rows: Vec<(String, Option<String>)> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT t.thread_id, a.output
                 FROM threads t
                 JOIN thread_attempts a ON a.thread_id = t.thread_id
                 WHERE t.work_state = 'idle' AND t.cancel_fenced = 0
                   AND a.state = 'suspended'
                   AND a.ordinal = (SELECT MAX(ordinal) FROM thread_attempts WHERE thread_id = t.thread_id)
                   AND EXISTS (SELECT 1 FROM thread_messages m WHERE m.thread_id = t.thread_id AND m.state = 'queued')
                 ORDER BY t.thread_id",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;
        let mut resumed = Vec::new();
        for (thread_id, output) in rows {
            let reason: Value = output
                .as_deref()
                .and_then(|o| serde_json::from_str(o).ok())
                .unwrap_or(Value::Null);
            let waiting_on: Vec<String> = reason["waiting_on"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str().map(str::to_owned))
                .collect();
            if waiting_on.is_empty() || !ready(&waiting_on) {
                continue;
            }
            if let Err(why) = self.resume_allowed(&thread_id)? {
                self.note_resume_blocked(&thread_id, why)?;
                continue;
            }
            self.kick(&thread_id);
            resumed.push(thread_id);
        }
        Ok(resumed)
    }

    /// A parked thread may not resume on its own any more: say why on the thread, once.
    /// Holds a thread until the automation tutorial is finished: nothing is driving it, so it
    /// shows as idle (like a limit wait) with a note, and the person's next message (sent in
    /// any mode) queues and starts a turn.
    pub(crate) fn park_for_tutorial(&self, thread_id: &str) -> Result<()> {
        self.tx(|tx| {
            let mut row = load_thread(tx, thread_id)?;
            if row.work_state == "working" {
                set_state(tx, &mut row, "idle")?;
            }
            Ok(())
        })?;
        self.note_resume_blocked(thread_id, crate::service::TUTORIAL_WAIT)
    }

    pub(crate) fn note_resume_blocked(&self, thread_id: &str, why: &str) -> Result<()> {
        self.tx(|tx| {
            let mut row = load_thread(tx, thread_id)?;
            let note = clip(&format!("waiting: {why}"), 300);
            let code = crate::failure::FailureCode::of_resume_block(why);
            // Said once; a note from before the code (a v4 database) still gets its code.
            let said = row.last_error.as_deref() == Some(note.as_str());
            if !said || row.last_error_code.is_none() {
                mark_last_error(&mut row, note, code);
                tx.execute(
                    SET_LAST_ERROR,
                    params![row.thread_id, row.last_error, code.as_str()],
                )?;
            }
            if !said {
                ev(
                    "THREAD.RESUME.BLOCKED",
                    json!({"threadId": row.thread_id, "reason": why}),
                )
                .tag("threadId", &row.thread_id)
                .tag("projectId", &row.project_id)
                .emit(tx)?;
            }
            Ok(())
        })
    }

    /// The thread that has waited longest on `account`'s limits: `(finished_ms, thread_id)`.
    pub fn oldest_waiting_on(&self, account: &str) -> Result<Option<(i64, String)>> {
        Ok(self.waiting_on(account)?.into_iter().next())
    }

    /// Threads waiting on `account`'s limits, longest-waiting first: `(finished_ms, thread_id)`.
    pub fn waiting_on(&self, account: &str) -> Result<Vec<(i64, String)>> {
        let rows: Vec<(String, Option<String>, Option<i64>)> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT t.thread_id, a.output,
                        CAST((julianday(a.finished_at) - 2440587.5) * 86400000 AS INTEGER)
                 FROM threads t
                 JOIN thread_attempts a ON a.thread_id = t.thread_id
                 WHERE t.work_state = 'idle' AND t.cancel_fenced = 0
                   AND a.state = 'suspended'
                   AND a.ordinal = (SELECT MAX(ordinal) FROM thread_attempts WHERE thread_id = t.thread_id)
                   AND EXISTS (SELECT 1 FROM thread_messages m WHERE m.thread_id = t.thread_id AND m.state = 'queued')",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(rows)
        })?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, output, at)| {
                let reason: Value = serde_json::from_str(output.as_deref()?).ok()?;
                let waits_on = reason["waiting_on"]
                    .as_array()?
                    .iter()
                    .any(|a| a.as_str().is_some_and(|i| i.eq_ignore_ascii_case(account)));
                waits_on.then(|| (at.unwrap_or(i64::MAX), id))
            })
            .collect::<Vec<_>>())
        .map(|mut v| {
            v.sort();
            v
        })
    }

    /// Try again with the person's own work: resumes this one thread if its rules still let it
    /// run on its own (else it stays parked and says why). Returns whether it was resumed.
    pub fn resume_one(&self, thread_id: &str) -> Result<bool> {
        let row = self.read(|c| load_thread(c, thread_id))?;
        if row.work_state != "idle" || row.cancel_fenced {
            return Ok(false);
        }
        if let Err(why) = self.resume_allowed(thread_id)? {
            self.note_resume_blocked(thread_id, why)?;
            return Ok(false);
        }
        self.kick(thread_id);
        Ok(true)
    }

    // -------------------------------------------------------------- drive

    pub(crate) fn thread_drive(&self, raw: Value) -> Result<Value> {
        let p: IdParams = parse(raw)?;
        self.drive(&p.thread_id)?;
        self.read(|c| thread_detail(c, &p.thread_id))
    }

    /// Runs the thread's queued turns until the queue drains, it blocks or it is fenced.
    /// Concurrent drives of one thread coalesce (the second returns immediately).
    pub fn drive(&self, thread_id: &str) -> Result<()> {
        self.attach_orch(thread_id)?;
        {
            let mut d = self.driving.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(rerun) = d.get_mut(thread_id) {
                *rerun = true;
                return Ok(());
            }
            d.insert(thread_id.to_owned(), false);
        }
        let mut guard = DriveGuard {
            threads: self,
            thread_id: thread_id.to_owned(),
            active: true,
        };
        let out = loop {
            let out = self.drive_inner(thread_id);
            self.steer_channels
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(thread_id);
            let mut driving = self.driving.lock().unwrap_or_else(|p| p.into_inner());
            if out.is_ok() && driving.get(thread_id) == Some(&true) {
                driving.insert(thread_id.to_owned(), false);
                continue;
            }
            driving.remove(thread_id);
            guard.active = false;
            break out;
        };
        let _ = self.process_wakes();
        out
    }

    fn drive_inner(&self, thread_id: &str) -> Result<()> {
        for _ in 0..256 {
            let Some(mut intent) = self.begin_attempt(thread_id)? else {
                self.cleanup_shared_scratch_if_terminal(thread_id);
                return Ok(());
            };
            if self.faults().hit("drive.before_turn") {
                return Ok(());
            }
            let orch = intent.orch.as_ref().map(|(project, repo)| {
                tamma_workflows::orc::workdir::acquire(
                    self.cfg.workspace.as_deref(),
                    project,
                    std::path::Path::new(repo),
                )
            });
            let conn = self.conn.clone();
            let cancel_tid = intent.thread_id.clone();
            let expected_gen = intent.generation;
            let cancel_fn: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                let c = conn.lock().unwrap_or_else(|p| p.into_inner());
                match c.query_row(
                    "SELECT work_state, generation, cancel_fenced FROM threads WHERE thread_id = ?1",
                    [&cancel_tid],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, i64>(2)? != 0,
                        ))
                    },
                ) {
                    Ok((state, generation, fenced)) => {
                        fenced || generation != expected_gen || state == "cancelled"
                    }
                    Err(_) => true,
                }
            });
            intent.request.is_cancelled = Some(crate::providers::CancelCheck(cancel_fn));
            let result = (|| {
                let (scratch_dir, _workspace_lease) =
                    self.prepare_scratch_dir(&intent, orch.as_ref())?;
                intent.request.scratch_dir = scratch_dir;
                let Some((ws, id)) = self.cfg.workspace.as_ref().zip(intent.worktree_id.as_ref())
                else {
                    self.faults().pass("drive.before_provider");
                    return self.cfg.providers.turn(&intent.request);
                };
                // A crash between begin and end can leave this thread's previous capture open.
                for prior in ws.checkpoints(id) {
                    if prior.state == tamma_git::checkpoint::CheckpointState::Open
                        && prior.run_id == thread_id
                    {
                        self.record_checkpoint(&ws.checkpoint_end(&prior.checkpoint_id)?, &intent)?;
                    }
                }
                let cp = ws.checkpoint_begin(id, thread_id, &intent.attempt_id)?;
                self.record_checkpoint(&cp, &intent)?;
                self.faults().pass("drive.before_provider");
                let result = self.cfg.providers.turn(&intent.request);
                self.record_checkpoint(&ws.checkpoint_end(&cp.checkpoint_id)?, &intent)?;
                result
            })();
            let stop = self.finish_attempt(&intent, result)?;
            self.process_wakes()?;
            if stop {
                self.cleanup_shared_scratch_if_terminal(thread_id);
                return Ok(());
            }
        }
        Ok(())
    }

    /// Resolves and prepares the turn's private (`0700`) scratch folder so the hub confines the
    /// turn with the OS command sandbox. Fails closed (`THREAD.WORKSPACE_UNAVAILABLE`) whenever a
    /// folder-backed mode cannot prepare its scratch folder.
    ///
    /// Returns an optional [`TurnWorkspaceLease`] for `worktree` and `shared` turns so concurrent
    /// cancellation defers deleting the thread's scratch folder and/or its managed worktree until
    /// every active turn using them has finished.
    fn prepare_scratch_dir<'a>(
        &'a self,
        intent: &AttemptIntent,
        orch: Option<&tamma_workflows::orc::workdir::OrcWorkdir>,
    ) -> Result<(Option<std::path::PathBuf>, Option<TurnWorkspaceLease<'a>>)> {
        match intent.workspace_mode.as_str() {
            "worktree" => {
                let (Some(ws), Some(id)) =
                    (self.cfg.workspace.as_ref(), intent.worktree_id.as_deref())
                else {
                    return Err(scratch_dir_unavailable());
                };
                let lease = self.acquire_workspace_lease(None, None, Some(id.to_owned()));
                let dir = ws.scratch_dir(id).map_err(|_| scratch_dir_unavailable())?;
                Ok((
                    Some(
                        tamma_core::paths::canonicalize(dir)
                            .map_err(|_| scratch_dir_unavailable())?,
                    ),
                    Some(lease),
                ))
            }
            "orch" => {
                let dir = orch
                    .filter(|w| w.path.is_some())
                    .and_then(|w| w.scratch_dir.as_deref())
                    .ok_or_else(scratch_dir_unavailable)?;
                Ok((
                    Some(
                        tamma_core::paths::canonicalize(dir)
                            .map_err(|_| scratch_dir_unavailable())?,
                    ),
                    None,
                ))
            }
            "shared" => {
                if let Some(managed_wt_id) = self
                    .cfg
                    .workspace
                    .as_ref()
                    .and_then(|ws| {
                        intent
                            .request
                            .cwd
                            .as_deref()
                            .and_then(|p| ws.worktree_containing(p))
                    })
                    .map(|rec| rec.worktree_id)
                {
                    let lease = self.acquire_workspace_lease(
                        Some(intent.thread_id.clone()),
                        Some(managed_wt_id.clone()),
                        Some(managed_wt_id.clone()),
                    );
                    let ws = self
                        .cfg
                        .workspace
                        .as_ref()
                        .ok_or_else(scratch_dir_unavailable)?;
                    let base = ws
                        .scratch_dir(&managed_wt_id)
                        .map_err(|_| scratch_dir_unavailable())?;
                    // Each shared child inside a managed worktree gets its own private subfolder
                    // inside the worktree's scratch area so concurrent children never collide on
                    // temp files, while worktree-level cleanup still removes everything together.
                    let dir = tamma_core::private_dir::ensure_private_dir(
                        &base,
                        &[SHARED_WT_SCRATCH_SUBDIR, &intent.thread_id],
                    )
                    .and_then(tamma_core::paths::canonicalize)
                    .map_err(|_| scratch_dir_unavailable())?;
                    Ok((Some(dir), Some(lease)))
                } else {
                    let lease =
                        self.acquire_workspace_lease(Some(intent.thread_id.clone()), None, None);
                    let dir = self.shared_scratch_dir(&intent.thread_id)?;
                    Ok((Some(dir), Some(lease)))
                }
            }
            "scratch" => Ok((None, None)),
            _ if intent.request.cwd.is_some() => Err(scratch_dir_unavailable()),
            _ => Ok((None, None)),
        }
    }

    fn acquire_workspace_lease(
        &self,
        shared_thread_id: Option<String>,
        shared_worktree_id: Option<String>,
        worktree_id: Option<String>,
    ) -> TurnWorkspaceLease<'_> {
        if let Some(tid) = shared_thread_id.as_ref() {
            let mut holds = self
                .shared_scratch_holds
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let entry = holds.entry(tid.clone()).or_default();
            entry.active += 1;
            if shared_worktree_id.is_some() {
                entry.worktree_id = shared_worktree_id.clone();
            }
        }
        if let Some(wt_id) = worktree_id.as_ref() {
            let mut holds = self
                .worktree_holds
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            holds.entry(wt_id.clone()).or_default().active += 1;
        }
        TurnWorkspaceLease {
            threads: self,
            shared_thread_id,
            shared_worktree_id,
            worktree_id,
        }
    }

    fn defer_worktree_removal_if_active(&self, wt_id: &str) -> bool {
        let mut holds = self
            .worktree_holds
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = holds.get_mut(wt_id) {
            if entry.active > 0 {
                entry.remove_pending = true;
                return true;
            }
        }
        false
    }

    fn finish_deferred_worktree_removal(&self, wt_id: &str) {
        let Some(ws) = self.cfg.workspace.as_ref() else {
            return;
        };
        let Ok(rec) = ws.get(wt_id) else {
            return;
        };
        let (ws_state, outcome) = match ws.dirt(&rec.worktree_path) {
            Ok(Some(_)) => (Some("preserved"), Some("preserved_dirty")),
            Ok(None) => match ws.remove(wt_id, &tamma_git::RemoveOptions::default()) {
                Ok(_) => (Some("removed"), Some("removed")),
                Err(_) => (None, None),
            },
            Err(_) => (None, None),
        };
        if let (Some(ws_state), Some(outcome)) = (ws_state, outcome) {
            let _ = self.tx(|tx| {
                let mut stmt =
                    tx.prepare("SELECT thread_id, project_id FROM threads WHERE worktree_id = ?1")?;
                let rows: Vec<(String, String)> = stmt
                    .query_map([wt_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .filter_map(std::result::Result::ok)
                    .collect();
                tx.execute(
                    "UPDATE threads SET workspace_state = ?2 WHERE worktree_id = ?1",
                    params![wt_id, ws_state],
                )?;
                for (thread_id, project_id) in rows {
                    ev(
                        "THREAD.CANCEL.SETTLED",
                        json!({
                            "threadId": thread_id,
                            "deferred": true,
                            "outcomes": [{"threadId": thread_id, "outcome": outcome}],
                        }),
                    )
                    .tag("threadId", &thread_id)
                    .tag("projectId", &project_id)
                    .emit(tx)?;
                }
                Ok(())
            });
        }
    }

    /// Per-thread private (`0700`) temp folder under `<threads root>/temp/<thread id>` for
    /// `shared` threads working in the project folder. Kept separate from `<threads root>/scratch`
    /// (which holds `scratch`-mode threads' own folders) and removed when the thread ends.
    fn shared_scratch_dir(&self, thread_id: &str) -> Result<std::path::PathBuf> {
        tamma_core::private_dir::ensure_private_dir(
            &self.cfg.root,
            &[SHARED_SCRATCH_SUBDIR, thread_id],
        )
        .and_then(tamma_core::paths::canonicalize)
        .map_err(|_| scratch_dir_unavailable())
    }

    /// Deletes a `shared` thread's private temp folder on disk without following symlinks.
    fn delete_shared_scratch_now(&self, thread_id: &str, worktree_id: Option<&str>) {
        let _ = tamma_core::private_dir::remove_private_dir(
            &self.cfg.root,
            &[SHARED_SCRATCH_SUBDIR, thread_id],
        );
        if let (Some(ws), Some(wt_id)) = (self.cfg.workspace.as_ref(), worktree_id) {
            let _ = tamma_core::private_dir::remove_private_dir(
                ws.root(),
                &["scratch", wt_id, SHARED_WT_SCRATCH_SUBDIR, thread_id],
            );
        }
    }

    /// Removes a `shared` thread's private temp folder without following symlinks, or defers
    /// removal until the last active turn holding the folder finishes.
    pub(crate) fn remove_shared_scratch(&self, thread_id: &str, worktree_path: Option<&str>) {
        let wt_id = worktree_path.and_then(|p| {
            self.cfg
                .workspace
                .as_ref()?
                .worktree_containing(Path::new(p))
                .map(|r| r.worktree_id)
        });
        {
            let mut holds = self
                .shared_scratch_holds
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(entry) = holds.get_mut(thread_id) {
                if entry.active > 0 {
                    entry.remove_pending = true;
                    if entry.worktree_id.is_none() {
                        entry.worktree_id = wt_id;
                    }
                    return;
                }
            }
        }
        self.delete_shared_scratch_now(thread_id, wt_id.as_deref());
    }

    /// Removes the `shared` temp folder of `thread_id` once its row is in a terminal state.
    fn cleanup_shared_scratch_if_terminal(&self, thread_id: &str) {
        let terminal_shared = self
            .read(|c| {
                Ok(c.query_row(
                    "SELECT workspace_mode, work_state, worktree_path FROM threads WHERE thread_id = ?1",
                    [thread_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                        ))
                    },
                )
                .optional()?)
            })
            .ok()
            .flatten()
            .filter(|(mode, state, _)| mode == "shared" && is_terminal(state));
        if let Some((_, _, wt_path)) = terminal_shared {
            self.remove_shared_scratch(thread_id, wt_path.as_deref());
        }
    }

    fn should_keep_shared_scratch(&self, thread_id: &str) -> bool {
        match self.read(|c| {
            Ok(c.query_row(
                "SELECT work_state FROM threads WHERE thread_id = ?1",
                [thread_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        }) {
            Ok(Some(state)) => !is_terminal(&state),
            Ok(None) => false,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "could not verify thread state during shared scratch sweep; keeping folder for next recovery"
                );
                true
            }
        }
    }

    /// Startup recovery sweep: removes `<threads root>/temp/<thread id>` folders and per-thread
    /// `<worktrees>/scratch/<wt id>/threads/<thread id>` folders left behind by terminal or
    /// deleted threads. Preserves any folder and retries on the next recovery if the database
    /// lookup itself fails.
    pub(crate) fn sweep_terminal_shared_scratches(&self) -> usize {
        let mut removed = 0;
        if let Ok(names) =
            tamma_core::private_dir::list_real_child_names(&self.cfg.root, &[SHARED_SCRATCH_SUBDIR])
        {
            for name in names {
                if !self.should_keep_shared_scratch(&name)
                    && tamma_core::private_dir::remove_private_dir(
                        &self.cfg.root,
                        &[SHARED_SCRATCH_SUBDIR, &name],
                    )
                    .is_ok()
                {
                    removed += 1;
                }
            }
        }
        if let Some(ws) = self.cfg.workspace.as_ref() {
            if let Ok(wt_ids) =
                tamma_core::private_dir::list_real_child_names(ws.root(), &["scratch"])
            {
                for wt_id in wt_ids {
                    let Ok(thread_ids) = tamma_core::private_dir::list_real_child_names(
                        ws.root(),
                        &["scratch", &wt_id, SHARED_WT_SCRATCH_SUBDIR],
                    ) else {
                        continue;
                    };
                    for thread_id in thread_ids {
                        if !self.should_keep_shared_scratch(&thread_id)
                            && tamma_core::private_dir::remove_private_dir(
                                ws.root(),
                                &["scratch", &wt_id, SHARED_WT_SCRATCH_SUBDIR, &thread_id],
                            )
                            .is_ok()
                        {
                            removed += 1;
                        }
                    }
                }
            }
        }
        removed
    }

    fn record_checkpoint(
        &self,
        cp: &tamma_git::TurnCheckpoint,
        intent: &AttemptIntent,
    ) -> Result<()> {
        self.tx(|tx| {
            ev("CHECKPOINT.CAPTURE.SUCCEEDED", json!({
                "checkpoint_id":cp.checkpoint_id, "worktree_id":cp.worktree_id, "turn_id":cp.turn_id,
                "state":cp.state, "attribution":cp.attribution,"thread_id":intent.thread_id,
                "label":intent.request.task, "projectId":intent.request.project_id
            })).tag("threadId",&intent.thread_id).tag("projectId",&intent.request.project_id).emit(tx)
        })
    }

    /// Commits an attempt intent (or settles a drained queue). `None` = nothing to run.
    fn begin_attempt(&self, thread_id: &str) -> Result<Option<AttemptIntent>> {
        let (resolved, targets, view) = {
            let row = self.read(|c| load_thread(c, thread_id))?;
            // The rules of every other repository it works under apply too. One that was taken
            // off the project's list, or whose folder is gone or now a link, stops the thread
            // below, when it has a message to handle.
            let ids = crate::delegation::rules_repos_of(&row);
            let resolved = self.resolve_for(row.repo_path.as_deref())?;
            // So does a project that is gone, or a project folder that is (a thread that works
            // under no other repository included).
            let folder_gone = row
                .repo_path
                .as_deref()
                .is_some_and(|folder| !Path::new(folder).is_dir());
            let targets = match self.repo_rules(&row.project_id, &ids) {
                Ok(_) if folder_gone => Err("the project folder is not there".to_owned()),
                Ok(targets) => Ok(targets),
                Err(e) if matches!(e.stable_code(), Some(codes::SCOPE | codes::PROJECT_GONE)) => {
                    Err(e.message)
                }
                Err(e) => return Err(e),
            };
            // Agent messaging, worked out before the transaction, from the config above; if
            // it cannot be (the database, or a project folder that is gone), the turn gets no
            // token.
            let view = match self.messaging_view(&row, Some(&resolved)) {
                Ok(view) => Some(view),
                Err(e) => {
                    tracing::warn!(
                        code = e.stable_code().unwrap_or("uncoded"),
                        "agent messaging could not be worked out; the turn gets no messaging token"
                    );
                    None
                }
            };
            (resolved, targets, view)
        };
        // A turn started by another agent's message is work nobody asked for: it waits until
        // the automation tutorial is finished. A person's own message always runs.
        let automation_on = self.cfg.governance.automation_on();
        let agent_head = !automation_on
            && self.read(|c| {
                Ok(c.query_row(
                    "SELECT sender_kind FROM thread_messages WHERE thread_id = ?1 AND (state = 'queued' OR (state='pending' AND sender_kind='agent'))
                     ORDER BY CASE WHEN mode='restart' THEN 0 WHEN state='queued' THEN 1 ELSE 2 END, ordinal LIMIT 1",
                    [thread_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?)
            })?
            .is_some_and(|kind| kind == "agent")
            // A person's waiting message (queued, or a steer for the next turn) means a person
            // asked: the thread runs.
            && !self.read(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM thread_messages WHERE thread_id = ?1 AND state IN ('queued', 'pending') AND sender_kind = 'user')",
                    [thread_id],
                    |r| r.get::<_, bool>(0),
                )?)
            })?;
        if agent_head {
            self.park_for_tutorial(thread_id)?;
            return Ok(None);
        }
        self.tx(|tx| {
            let mut row = load_thread(tx, thread_id)?;
            if is_terminal(&row.work_state) || row.cancel_fenced || row.workspace_state == "pending" {
                return Ok(None);
            }
            // The project thread waits for its orch worktree; it never runs without it.
            if row.workspace_mode == "orch" && row.worktree_path.is_none() {
                return Ok(None);
            }
            if matches!(row.work_state.as_str(), "waiting_for_approval" | "waiting_for_children") {
                return Ok(None);
            }
            let head: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT message_id, mode, body FROM thread_messages WHERE thread_id = ?1 AND (state = 'queued' OR (state='pending' AND sender_kind='agent'))
                     ORDER BY CASE WHEN mode='restart' THEN 0 WHEN state='queued' THEN 1 ELSE 2 END, ordinal LIMIT 1",
                    [&row.thread_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((message_id, mode, body)) = head else {
                settle_drained(tx, &mut row)?;
                return Ok(None);
            };
            let targets = match &targets {
                Ok(targets) => targets,
                Err(why) => {
                    fail(
                        tx,
                        &mut row,
                        &format!("the repository it works in changed and needs a look first: {why}"),
                        crate::failure::FailureCode::ResumeBlocked,
                    )?;
                    return Ok(None);
                }
            };
            // A role a repository now defines differently from the project does not run.
            if !crate::delegation::same_role_everywhere(&resolved, targets, &row.role_id) {
                fail(
                    tx,
                    &mut row,
                    "the project and the repository it works in define its role differently",
                    crate::failure::FailureCode::ResumeBlocked,
                )?;
                return Ok(None);
            }
            // Every rule set defines the role the same way (checked above), so one budget.
            let max_turns = resolved
                .role(&row.role_id)
                .and_then(|r| r["max_turns"].as_i64())
                .unwrap_or(80);
            if row.turns >= max_turns {
                fail(
                    tx,
                    &mut row,
                    &format!("role turn budget of {max_turns} exhausted"),
                    crate::failure::FailureCode::TurnBudgetExhausted,
                )?;
                return Ok(None);
            }
            let mut steers: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT message_id, body FROM thread_messages WHERE thread_id = ?1 AND mode = 'steer' AND state = 'pending' AND message_id != ?2 ORDER BY ordinal",
                )?;
                let rows = stmt
                    .query_map(params![row.thread_id,message_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                rows
            };
            let context = self.context_since_last_turn(tx, &row)?;
            let body = crate::messaging::wrap_body(tx,&message_id,&body)?;
            for (id,text) in &mut steers { *text=crate::messaging::wrap_body(tx,id,text)?; }
            let input = compose_input(&resolved, &row, &mode, &body, &steers, &context);
            let attempt_id = Uuid::now_v7().to_string();
            let ordinal: i64 = tx.query_row(
                "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM thread_attempts WHERE thread_id = ?1",
                [&row.thread_id],
                |r| r.get(0),
            )?;
            // Start each attempt with an empty `model_id` so a failed/suspended attempt with no
            // provider evidence never inherits an earlier attempt's reported model.
            tx.execute(
                "INSERT INTO thread_attempts (attempt_id, thread_id, ordinal, generation, message_id, state, provider_instance_id, model_id, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6, NULL, ?7)",
                params![attempt_id, row.thread_id, ordinal, row.generation, message_id, row.provider_instance_id, now()],
            )?;
            tx.execute(
                "UPDATE thread_messages SET state = 'active', attempt_id = ?2 WHERE message_id = ?1",
                params![message_id, attempt_id],
            )?;
            for id in std::iter::once(&message_id).chain(steers.iter().map(|(id, _)| id)) {
                ev("THREAD.MESSAGE.DELIVERED", json!({"messageId": id, "attemptId": attempt_id}))
                    .tag("threadId", &row.thread_id).emit(tx)?;
            }
            for (sid, _) in &steers {
                tx.execute(
                    "UPDATE thread_messages SET state = 'applied', attempt_id = ?2 WHERE message_id = ?1",
                    params![sid, attempt_id],
                )?;
            }
            // A new attempt is running: why the last one stopped no longer applies, even if
            // this one is cancelled before it settles.
            if row.last_error.is_some() || row.last_error_code.is_some() {
                row.last_error = None;
                row.last_error_code = None;
                tx.execute(
                    "UPDATE threads SET last_error = NULL, last_error_code = NULL WHERE thread_id = ?1",
                    [&row.thread_id],
                )?;
            }
            let routing_role = crate::delegation::routing_role_of(&resolved, &row.role_id);
            let effective_role = crate::delegation::effective_role_of(&resolved, &row.role_id);
            let prev_effective = row
                .options
                .get("effective_role")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if prev_effective.as_deref() != Some(effective_role.as_str()) {
                if !row.options.is_object() {
                    row.options = json!({});
                }
                if let Some(o) = row.options.as_object_mut() {
                    o.insert("effective_role".into(), json!(effective_role));
                }
                tx.execute(
                    "UPDATE threads SET options = ?2 WHERE thread_id = ?1",
                    params![row.thread_id, row.options.to_string()],
                )?;
                if let Some(previous_role) = prev_effective {
                    ev(
                        "THREAD.ROLE.UPDATED",
                        json!({
                            "threadId": row.thread_id,
                            "parentThreadId": row.parent_thread_id,
                            "projectId": row.project_id,
                            "persona": row.role_id,
                            "previousRole": previous_role,
                            "role": effective_role,
                            "routingRole": routing_role,
                        }),
                    )
                    .tag("threadId", &row.thread_id)
                    .tag_opt("parentThreadId", row.parent_thread_id.as_deref())
                    .tag("projectId", &row.project_id)
                    .emit(tx)?;
                    // When the child was already in `working`, `set_state(tx, &mut row, "working")`
                    // below is a no-op; emit a status projection update immediately so live
                    // sub-thread consumers don't keep showing the stale admission role while it runs.
                    if row.is_child() && row.work_state == "working" {
                        ev(
                            "SUBTHREAD.STATUS.CHANGED",
                            json!({
                                "subThreadId": row.thread_id,
                                "projectId": row.project_id,
                                "agent": effective_role,
                                "persona": row.role_id,
                                "title": row.title,
                                "status": desktop_status(&row.work_state),
                                "workState": row.work_state,
                            }),
                        )
                        .tag("threadId", &row.thread_id)
                        .tag("projectId", &row.project_id)
                        .emit(tx)?;
                    }
                }
            }
            set_state(tx, &mut row, "working")?;
            ev(
                "THREAD.ATTEMPT.STARTED",
                json!({
                    "threadId": row.thread_id,
                    "attemptId": attempt_id,
                    "ordinal": ordinal,
                    "generation": row.generation,
                    "steers": steers.len(),
                    "launch": "local",
                    "role": effective_role,
                    "persona": row.role_id,
                }),
            )
            .tag("threadId", &row.thread_id)
            .tag("projectId", &row.project_id)
            .emit(tx)?;
            let agent_token = if self.messaging_off(tx, &row, view.as_ref(), "enabled")?.is_none() { Some(crate::messaging::AgentToken::mint(tx,&row,&attempt_id)?) } else { None };
            let execution=self.steer_execution(&row.thread_id,&attempt_id);
            // Where this one turn starts in the role's ranking: a person's live switch (used
            // once, then cleared), or a review panel member's model family. Never a pin.
            let start_at = match row.options.get(NEXT_TURN_START) {
                Some(next) => {
                    let start = next["instance_id"].as_str().map(|i| (i.to_owned(), next["model"].as_str().unwrap_or_default().to_owned()));
                    let mut options = row.options.clone();
                    if let Some(o) = options.as_object_mut() { o.remove(NEXT_TURN_START); }
                    tx.execute("UPDATE threads SET options = ?2 WHERE thread_id = ?1", params![row.thread_id, options.to_string()])?;
                    start
                }
                None if row.panel_id.is_some() => row.provider_instance_id.clone().map(|i| (i, row.model_id.clone().unwrap_or_default())),
                None => None,
            };
            let cwd_now = match row.workspace_mode.as_str() {
                "worktree" | "orch" => row.worktree_path.as_deref(),
                "scratch" => None,
                _ => row.worktree_path.as_deref().or(row.repo_path.as_deref()),
            };
            let orch = orch_of(tx, &row, cwd_now)?;
            Ok(Some(AttemptIntent {
                orch,
                workspace_mode: row.workspace_mode.clone(),
                message_id,
                attempt_id,
                ordinal,
                generation: row.generation,
                thread_id: row.thread_id.clone(),
                worktree_id: row.worktree_id.clone(),
                request: TurnRequest {
                    cwd: match row.workspace_mode.as_str() {
                        "worktree" => Some(row.worktree_path.as_ref().ok_or_else(|| ThreadsError::invalid("Missing delegated worktree"))?.into()),
                        "orch" => row.worktree_path.as_ref().map(Into::into),
                        "scratch" => None,
                        _ => cwd_now.map(Into::into),
                    },
                    scratch_dir: None,
                    agent_token,
                    execution,
                    is_cancelled: None,
                    route: row.thread_id.clone(),
                    start_at,
                    role: routing_role,
                    run_id: row.root_workflow_id.clone(),
                    project_id: row.project_id.clone(),
                    task: row.task.clone(),
                    input,
                },
            }))
        })
    }

    /// Context entries (merged-back outputs, steer mirrors, child notices) added since this
    /// thread's last completed turn — what the parent `orc` sees on its next turn.
    fn context_since_last_turn(&self, conn: &Connection, row: &ThreadRow) -> Result<Vec<Value>> {
        let since: String = conn
            .query_row(
                "SELECT COALESCE(MAX(finished_at), '') FROM thread_attempts WHERE thread_id = ?1 AND state = 'completed'",
                [&row.thread_id],
                |r| r.get(0),
            )?;
        let mut stmt = conn.prepare(
            "SELECT kind, source_thread_id, payload FROM thread_context WHERE thread_id = ?1 AND created_at > ?2 ORDER BY entry_id LIMIT 64",
        )?;
        let rows = stmt
            .query_map(params![row.thread_id, since], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|(kind, src, payload)| json!({"kind": kind, "source_thread_id": src, "payload": serde_json::from_str::<Value>(&payload).unwrap_or(Value::Null)}))
            .collect())
    }

    /// Settles an attempt. Returns `true` when the drive loop should stop.
    fn finish_attempt(&self, intent: &AttemptIntent, result: Result<TurnResult>) -> Result<bool> {
        let left_out_settings = intent.request.execution.take_project_settings_left_out();
        let no_sandbox_notice = intent
            .request
            .execution
            .sandbox_controller()
            .no_sandbox_notice();
        self.tx(|tx| {
            let mut row = load_thread(tx, &intent.thread_id)?;
            let attempt_state: String = tx.query_row(
                "SELECT state FROM thread_attempts WHERE attempt_id = ?1",
                [&intent.attempt_id],
                |r| r.get(0),
            )?;
            // Generation fence: a cancelled / restarted attempt's result is discarded.
            if row.generation != intent.generation || row.cancel_fenced || attempt_state != "running" {
                tx.execute(
                    "UPDATE thread_attempts SET state = CASE WHEN state = 'running' THEN 'superseded' ELSE state END, finished_at = COALESCE(finished_at, ?2) WHERE attempt_id = ?1",
                    params![intent.attempt_id, now()],
                )?;
                ev(
                    "THREAD.ATTEMPT.FENCED",
                    json!({"threadId": row.thread_id, "attemptId": intent.attempt_id, "generation": intent.generation, "current": row.generation}),
                )
                .tag("threadId", &row.thread_id)
                .emit(tx)?;
                return Ok(row.cancel_fenced || is_terminal(&row.work_state));
            }
            if !left_out_settings.is_empty() {
                record_project_settings_notice(tx, &row, &left_out_settings)?;
            }
            if let Some((reason, asks_before_actions)) = no_sandbox_notice {
                record_no_sandbox_notice(tx, &row, reason, asks_before_actions)?;
            }
            match result {
                Err(e) => {
                    tx.execute(
                        "UPDATE thread_attempts SET state = 'failed', output = ?2, finished_at = ?3 WHERE attempt_id = ?1",
                        params![intent.attempt_id, clip(&e.message, 500), now()],
                    )?;
                    fail(tx, &mut row, &e.message, crate::failure::FailureCode::of_turn_error(&e))?;
                    Ok(true)
                }
                Ok(r) if r.reason.as_ref().is_some_and(|v| v["reconcile_required"] == true) => {
                    // A full disk is still the reason it stopped: the thread fails with
                    // `DISK.FULL`, and says the workspace needs a look too.
                    let disk_full = r.reason.as_ref().is_some_and(|v| v["error_kind"] == "disk_full");
                    let (detail, code) = if disk_full {
                        (
                            "The disk is full. Free space (Settings → Storage → Free space), then continue. A previous tool call may have changed the workspace; inspect its state before starting new work.",
                            crate::failure::FailureCode::DiskFull,
                        )
                    } else {
                        (
                            "A previous tool call may have changed the workspace. Inspect its state before starting new work.",
                            crate::failure::FailureCode::ReconcileRequired,
                        )
                    };
                    tx.execute(
                        "UPDATE thread_attempts SET state = 'failed', output = ?2, finished_at = ?3 WHERE attempt_id = ?1",
                        params![intent.attempt_id, detail, now()],
                    )?;
                    tx.execute(
                        "UPDATE thread_messages SET state = 'failed' WHERE message_id = ?1",
                        [&intent.message_id],
                    )?;
                    fail(tx, &mut row, detail, code)?;
                    Ok(true)
                }
                Ok(r) if r.status != "completed" => {
                    tx.execute(
                        "UPDATE thread_attempts SET state = 'suspended', output = ?2, finished_at = ?3 WHERE attempt_id = ?1",
                        params![intent.attempt_id, r.reason.as_ref().map(Value::to_string), now()],
                    )?;
                    tx.execute(
                        "UPDATE thread_messages SET state = 'queued', attempt_id = NULL WHERE attempt_id = ?1 AND state = 'active'",
                        [&intent.attempt_id],
                    )?;
                    tx.execute(
                        "UPDATE thread_messages SET state = 'pending', attempt_id = NULL WHERE attempt_id = ?1 AND state = 'applied'",
                        [&intent.attempt_id],
                    )?;
                    let reason = r.reason.clone().unwrap_or_else(|| json!({"status": r.status}));
                    let code = crate::failure::FailureCode::of_suspension(&reason);
                    // A full disk names itself: free space, then continue.
                    let why = if code == crate::failure::FailureCode::DiskFull {
                        "disk_full"
                    } else {
                        reason["reason"].as_str().unwrap_or("unavailable")
                    };
                    mark_last_error(&mut row, clip(&format!("suspended: {why}"), 300), code);
                    tx.execute(
                        SET_LAST_ERROR,
                        params![row.thread_id, row.last_error, code.as_str()],
                    )?;
                    set_state(tx, &mut row, "idle")?;
                    ev(
                        "THREAD.ATTEMPT.SUSPENDED",
                        json!({
                            "threadId": row.thread_id, "attemptId": intent.attempt_id, "reason": reason["reason"],
                            "nextEligibleAtMs": reason["next_eligible_at_ms"],
                            // A full disk stops the thread with the typed outcome and the cleanup
                            // that frees space: never a silent failure.
                            "diskFull": (code == crate::failure::FailureCode::DiskFull)
                                .then(tamma_core::disk_full::outcome_json),
                        }),
                    )
                    .tag("threadId", &row.thread_id)
                    .emit(tx)?;
                    notify_parent(tx, &row, "suspended", json!({"reason": reason["reason"], "detail": reason["detail"]}))?;
                    Ok(true)
                }
                Ok(r) => {
                    self.record_completed_turn(tx, &mut row, intent, &r)?;
                    Ok(false)
                }
            }
        })
    }

    fn record_completed_turn(
        &self,
        tx: &Transaction<'_>,
        row: &mut ThreadRow,
        intent: &AttemptIntent,
        r: &TurnResult,
    ) -> Result<()> {
        let output = clip(&r.output, 64 * 1024);
        // Providers can quote the working directory from their turn prompt.
        // Keep local paths out of the summary mirrored into durable events.
        let summary = match intent.request.cwd.as_deref().and_then(|p| p.to_str()) {
            Some(cwd) => clip(&r.output.replace(cwd, "[workspace]"), 2000),
            None => clip(&r.output, 2000),
        };
        let previous = row.provider_instance_id.clone();
        let reported_model = r.reported_model.clone().or_else(|| r.model.clone());
        let requested_model = r.requested_model.clone();
        tx.execute(
            "UPDATE thread_attempts SET state = 'completed', provider_instance_id = ?2, model_id = ?3, requested_model = ?4, output = ?5, handoff = ?6, switched_from = ?7, tokens = ?8, finished_at = ?9 WHERE attempt_id = ?1",
            params![
                intent.attempt_id,
                r.instance_id,
                reported_model,
                requested_model,
                output,
                r.handoff.as_ref().map(Value::to_string),
                previous.as_ref().filter(|p| r.instance_id.as_ref() != Some(*p)),
                i64::try_from(r.output_tokens).unwrap_or(0),
                now()
            ],
        )?;
        tx.execute(
            "UPDATE thread_messages SET state = 'done' WHERE attempt_id = ?1 AND state = 'active'",
            [&intent.attempt_id],
        )?;
        row.turns += 1;
        row.tokens += i64::try_from(r.output_tokens).unwrap_or(0);
        row.summary = Some(summary.clone());
        row.last_error = None;
        row.last_error_code = None;
        if r.instance_id.is_some() {
            row.provider_instance_id = r.instance_id.clone();
            if reported_model.is_some() || row.panel_id.is_none() {
                row.model_id = reported_model.clone();
            }
        }
        tx.execute(
            "UPDATE threads SET turns = ?2, tokens = ?3, summary = ?4, provider_instance_id = ?5, model_id = ?6, last_error = NULL, last_error_code = NULL, updated_at = ?7 WHERE thread_id = ?1",
            params![row.thread_id, row.turns, row.tokens, row.summary, row.provider_instance_id, row.model_id, now()],
        )?;
        record_outputs(tx, row, &intent.attempt_id, &output)?;
        ev(
            "THREAD.TURN.COMPLETED",
            json!({
                "threadId": row.thread_id,
                "attemptId": intent.attempt_id,
                "ordinal": intent.ordinal,
                "providerInstanceId": r.instance_id,
                "model": reported_model,
                "reportedModel": reported_model,
                "requestedModel": requested_model,
                "outputTokens": r.output_tokens,
                "failoverAttempts": r.attempts.len(),
                "launch": "local",
            }),
        )
        .tag("threadId", &row.thread_id)
        .tag("projectId", &row.project_id)
        .tag_opt("providerInstanceId", r.instance_id.as_deref())
        .emit(tx)?;
        if let (Some(from), Some(to)) = (&previous, &r.instance_id) {
            if from != to {
                let reason = if r.attempts.len() > 1 {
                    "failover"
                } else if row.target_instance_id.as_deref() == Some(to.as_str()) {
                    "switch_back"
                } else {
                    "routing"
                };
                self.provider_switched(
                    tx,
                    row,
                    from,
                    to,
                    reported_model.as_deref(),
                    requested_model.as_deref(),
                    reason,
                    r.handoff.as_ref(),
                )?;
            }
        }
        if row.is_child() {
            ev(
                "SUBTHREAD.OUTPUT.APPENDED",
                json!({"subThreadId": row.thread_id, "projectId": row.project_id, "text": clip(&summary, 500), "who": "agent", "messageId":intent.message_id}),
            )
            .tag("threadId", &row.thread_id)
            .emit(tx)?;
            let mut stmt = tx.prepare("SELECT message_id FROM thread_messages WHERE attempt_id=?1 AND mode='steer' AND state IN ('applied','done') ORDER BY ordinal")?;
            let messages = stmt.query_map([&intent.attempt_id], |r| r.get::<_, String>(0))?;
            for message in messages {
                let steer = message?;
                ev(
                    "SUBTHREAD.STEER.REPLIED",
                    json!({"subThreadId": row.thread_id, "projectId": row.project_id, "text": clip(&summary, 500), "steerEventId": steer}),
                )
                .tag("threadId", &row.thread_id)
                .emit(tx)?;
            }
        }
        Ok(())
    }

    /// Records a provider switch on a thread (`THREAD.PROVIDER.SWITCHED` + a parent notice).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn provider_switched(
        &self,
        tx: &Transaction<'_>,
        row: &ThreadRow,
        from: &str,
        to: &str,
        reported_model: Option<&str>,
        requested_model: Option<&str>,
        reason: &str,
        handoff: Option<&Value>,
    ) -> Result<()> {
        let family = reported_model
            .or(requested_model)
            .map(|m| model_family(m, None));
        ev(
            "THREAD.PROVIDER.SWITCHED",
            json!({
                "threadId": row.thread_id,
                "parentThreadId": row.parent_thread_id,
                "from": from,
                "to": to,
                "model": reported_model,
                "reportedModel": reported_model,
                "requestedModel": requested_model,
                "reason": reason,
                "handoffStrategy": handoff.and_then(|h| h["strategy"].as_str()),
                "coveredRuns": handoff.and_then(|h| h["covered_runs"].as_array()).map(Vec::len),
            }),
        )
        .tag("threadId", &row.thread_id)
        .tag("providerInstanceId", to)
        .tag("projectId", &row.project_id)
        .emit(tx)?;
        notify_parent(
            tx,
            row,
            "provider_switched",
            json!({"from": from, "to": to, "reason": reason}),
        )?;
        if let (Some(panel), Some(fam)) = (&row.panel_id, family) {
            crate::delegation::panel_member_family_changed(tx, panel, row, &fam)?;
        }
        Ok(())
    }

    // -------------------------------------------------------------- cancel

    pub(crate) fn thread_cancel(&self, raw: Value, _principal: &str) -> Result<Value> {
        let p: CancelParams = parse(raw)?;
        let cancel_id = Uuid::now_v7().to_string();
        let reason = p
            .reason
            .as_deref()
            .map(|r| clip(r, 300))
            .unwrap_or_else(|| "cancelled".into());
        // 1. One transaction fences the whole subtree before any cleanup runs.
        let fenced = self.tx(|tx| {
            let rows = subtree(tx, &p.thread_id)?;
            if rows.iter().all(|r| is_terminal(&r.work_state)) {
                return Ok(Vec::new());
            }
            let ts = now();
            let mut fenced = Vec::new();
            for mut r in rows {
                let was_terminal = is_terminal(&r.work_state);
                tx.execute(
                    "UPDATE threads SET cancel_fenced = 1, generation = generation + 1, updated_at = ?2 WHERE thread_id = ?1",
                    params![r.thread_id, ts],
                )?;
                r.generation += 1;
                r.cancel_fenced = true;
                tx.execute(
                    "UPDATE thread_messages SET state = 'cancelled' WHERE thread_id = ?1 AND state IN ('queued', 'active', 'pending')",
                    [&r.thread_id],
                )?;
                tx.execute(
                    "UPDATE thread_attempts SET state = 'superseded', finished_at = ?2 WHERE thread_id = ?1 AND state = 'running'",
                    params![r.thread_id, ts],
                )?;
                tx.execute(
                    "UPDATE thread_approvals SET state = 'revoked', resolved_at = ?2 WHERE thread_id = ?1 AND state = 'pending'",
                    params![r.thread_id, ts],
                )?;
                tx.execute(
                    "UPDATE wake_effects SET state = 'settled', settled_at = ?2 WHERE parent_thread_id = ?1 AND state = 'pending'",
                    params![r.thread_id, ts],
                )?;
                if !was_terminal {
                    set_state(tx, &mut r, "cancelled")?;
                }
                fenced.push(r);
            }
            if let Some(root) = fenced.first() {
                ev(
                    "THREAD.CANCEL.REQUESTED",
                    json!({
                        "threadId": root.thread_id,
                        "cancelId": cancel_id,
                        "reason": reason,
                        "subtree": fenced.iter().map(|r| r.thread_id.clone()).collect::<Vec<_>>(),
                    }),
                )
                .tag("threadId", &root.thread_id)
                .tag("projectId", &root.project_id)
                .emit(tx)?;
                notify_parent(tx, root, "cancelled", json!({"cancel_id": cancel_id, "reason": reason}))?;
                if let Some(panel) = root.panel_id.clone() {
                    crate::delegation::panel_member_settled(tx, &panel, root)?;
                }
            }
            Ok(fenced)
        })?;
        // 2. Ask active provider turns in the fenced subtree to cancel before cleaning up.
        for r in &fenced {
            self.cfg.providers.cancel_thread_turns(
                &r.project_id,
                &r.thread_id,
                r.parent_thread_id.is_none(),
            );
        }
        // 3. Settle checkouts after the fence: dirty or foreign content is preserved, and any
        //    shared scratch folder still held by an in-flight turn is removed once it exits.
        let mut outcomes = Vec::new();
        for r in &fenced {
            let (outcome, detail) = self.cleanup_workspace(r);
            outcomes.push((r.thread_id.clone(), r.project_id.clone(), outcome, detail));
        }
        let response = self.tx(|tx| {
            for (thread, _, outcome, detail) in &outcomes {
                // Models read the stored outcome (`thread.get`); only this reply has the names.
                let mut detail = detail.clone();
                if let Some(detail) = detail.as_object_mut() {
                    detail.remove(crate::error::NESTED);
                }
                tx.execute(
                    "INSERT OR REPLACE INTO cleanup_outcomes (thread_id, cancel_id, outcome, detail, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![thread, cancel_id, outcome, detail.to_string(), now()],
                )?;
                tx.execute(
                    "UPDATE threads SET workspace_state = CASE ?2 WHEN 'removed' THEN 'removed' WHEN 'preserved_dirty' THEN 'preserved' ELSE workspace_state END WHERE thread_id = ?1",
                    params![thread, outcome],
                )?;
            }
            let list: Vec<Value> = outcomes
                .iter()
                .map(|(t, _, o, d)| json!({"thread_id": t, "outcome": o, "detail": d}))
                .collect();
            if let Some((root, project, _, _)) = outcomes.first() {
                ev(
                    "THREAD.CANCEL.SETTLED",
                    json!({
                        "threadId": root,
                        "cancelId": cancel_id,
                        "outcomes": outcomes.iter().map(|(t, _, o, _)| json!({"threadId": t, "outcome": o})).collect::<Vec<_>>(),
                    }),
                )
                .tag("threadId", root)
                .tag("projectId", project)
                .emit(tx)?;
            }
            Ok(json!({"cancel_id": cancel_id, "cancelled": fenced.len(), "outcomes": list}))
        })?;
        self.process_wakes()?;
        Ok(response)
    }

    /// Removes a clean managed worktree; preserves dirty and foreign content.
    fn cleanup_workspace(&self, r: &ThreadRow) -> (&'static str, Value) {
        match r.workspace_mode.as_str() {
            "worktree" => {
                let (Some(ws), Some(wt_id)) = (&self.cfg.workspace, &r.worktree_id) else {
                    return ("none", json!({"reason": "no checkout was created"}));
                };
                if self.defer_worktree_removal_if_active(wt_id) {
                    return (
                        "deferred",
                        json!({"reason": "waiting for active turn in worktree to finish"}),
                    );
                }
                let Ok(rec) = ws.get(wt_id) else {
                    return (
                        "none",
                        json!({"reason": "checkout is no longer registered"}),
                    );
                };
                match ws.dirt(&rec.worktree_path) {
                    Ok(Some(dirt)) => {
                        let mut detail = json!({"branch": rec.branch});
                        match dirt {
                            tamma_git::Dirt::Own => {
                                detail["reason"] = json!("uncommitted edits are preserved");
                            }
                            tamma_git::Dirt::Nested(nested) => {
                                detail["reason"] = json!(
                                    "a repository nested in the checkout has uncommitted edits \
                                     or can't be checked safely; the checkout is preserved"
                                );
                                detail[crate::error::NESTED] =
                                    json!(tamma_git::nested::names(&nested));
                            }
                        }
                        ("preserved_dirty", detail)
                    }
                    Ok(None) => match ws.remove(wt_id, &tamma_git::RemoveOptions::default()) {
                        Ok(o) => ("removed", json!({"branch_retained": o.branch_retained})),
                        Err(e) => (
                            "preserved_foreign",
                            json!({"reason": clip(&e.to_string(), 200)}),
                        ),
                    },
                    Err(_) => (
                        "preserved_foreign",
                        json!({"reason": "checkout state could not be verified"}),
                    ),
                }
            }
            "scratch" if r.is_child() => {
                let dir = self.cfg.root.join("scratch").join(&r.thread_id);
                match std::fs::remove_dir(&dir) {
                    Ok(()) => ("removed", json!({})),
                    Err(_) if !dir.exists() => ("none", json!({})),
                    Err(_) => (
                        "preserved_dirty",
                        json!({"reason": "scratch directory is not empty"}),
                    ),
                }
            }
            "shared" => {
                self.remove_shared_scratch(&r.thread_id, r.worktree_path.as_deref());
                ("shared_untouched", json!({}))
            }
            _ => ("shared_untouched", json!({})),
        }
    }

    // -------------------------------------------------------------- merge_back

    pub(crate) fn thread_merge_back(&self, raw: Value) -> Result<Value> {
        let p: MergeParams = parse(raw)?;
        let child = self.read(|c| load_thread(c, &p.thread_id))?;
        let Some(parent) = child.parent_thread_id.clone() else {
            return Err(ThreadsError::invalid("merge_back needs a child thread"));
        };
        // The project thread works in a detached orch checkout: there is no branch to merge into.
        if self.read(|c| load_thread(c, &parent))?.workspace_mode == "orch" {
            let branch = child.branch.as_deref().unwrap_or_default();
            return Err(ThreadsError::conflict(
                codes::WORKSPACE,
                format!(
                    "the project thread has no branch; the child's work is on {}",
                    branch.strip_prefix("refs/heads/").unwrap_or(branch)
                ),
            ));
        }
        if child.work_state != "completed" {
            return Err(ThreadsError::conflict(
                codes::NOT_MERGEABLE,
                format!(
                    "only completed threads merge back (thread is `{}`)",
                    child.work_state
                ),
            ));
        }

        self.tx(|tx| {
            let parent_row = load_thread(tx, &parent)?;
            guard_live(&parent_row).map_err(|_| {
                ThreadsError::conflict(codes::TERMINAL, "the parent thread no longer accepts merged context")
            })?;
            let point: i64 = tx.query_row(
                "SELECT COALESCE(MAX(ordinal), 0) FROM thread_attempts WHERE thread_id = ?1 AND state = 'completed'",
                [&child.thread_id],
                |r| r.get(0),
            )?;
            let receipt_key = format!("merge_back:{}:{point}", child.thread_id);
            if let Some(prev) = tx
                .query_row(
                    "SELECT payload FROM thread_transfers WHERE receipt_key = ?1",
                    [&receipt_key],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                let mut v: Value = serde_json::from_str(&prev)?;
                v["replayed"] = json!(true);
                return Ok(v);
            }
            let diff = self.merge_workspace(&child, &parent_row)?;
            let documents = documents_of(tx, &child.thread_id)?;
            let transfer_id = Uuid::now_v7().to_string();
            let payload = json!({
                "transfer_id": transfer_id,
                "kind": "merge_back",
                "source_thread_id": child.thread_id,
                "target_thread_id": parent,
                "source_point": point,
                "summary": child.summary,
                "documents": documents,
                "diff": diff,
                "replayed": false,
            });
            tx.execute(
                "INSERT INTO thread_transfers (transfer_id, kind, receipt_key, source_thread_id, target_thread_id, source_point, payload, created_at)
                 VALUES (?1, 'merge_back', ?2, ?3, ?4, ?5, ?6, ?7)",
                params![transfer_id, receipt_key, child.thread_id, parent, point, payload.to_string(), now()],
            )?;
            tx.execute(
                "INSERT INTO thread_context (thread_id, kind, source_thread_id, payload, created_at) VALUES (?1, 'merge_back', ?2, ?3, ?4)",
                params![parent, child.thread_id, payload.to_string(), now()],
            )?;
            ev(
                "THREAD.TRANSFER.COMMITTED",
                json!({
                    "transferId": transfer_id,
                    "kind": "merge_back",
                    "sourceThreadId": child.thread_id,
                    "targetThreadId": parent,
                    "sourcePoint": point,
                    "documents": documents.len(),
                    "filesChanged": diff["files_changed"],
                }),
            )
            .tag("threadId", &parent)
            .tag("childThreadId", &child.thread_id)
            .tag("projectId", &child.project_id)
            .emit(tx)?;
            Ok(payload)
        })
    }

    fn merge_workspace(&self, child: &ThreadRow, parent: &ThreadRow) -> Result<Value> {
        if child.workspace_mode != "worktree" {
            return Ok(json!({"files_changed":0,"files":[],"workspace_mode":child.workspace_mode}));
        }
        let ws = self
            .cfg
            .workspace
            .as_ref()
            .ok_or_else(|| ThreadsError::invalid("Workspace unavailable"))?;
        let id = child
            .worktree_id
            .as_deref()
            .ok_or_else(|| ThreadsError::invalid("Missing child checkout"))?;
        let parent_path = parent
            .worktree_path
            .as_ref()
            .or(parent.repo_path.as_ref())
            .ok_or_else(|| ThreadsError::invalid("Missing parent checkout"))?;
        let target = child.options["target_branch"]
            .as_str()
            .or(parent.branch.as_deref());
        let merged = ws.merge_back(id, std::path::Path::new(parent_path), target)?;
        let oid = merged.commit;
        let rec = ws.get(id)?;
        let paths = ws
            .git()
            .cmd(&rec.worktree_path)
            .args([
                "diff",
                "--name-only",
                "-z",
                &rec.resolved_base_oid,
                &oid,
                "--",
            ])
            .run()?;
        let mut files = tamma_git::runner::split_nul(&paths.stdout);
        let shown: Vec<_> = files
            .by_ref()
            .take(500)
            .map(String::from_utf8_lossy)
            .collect();
        Ok(
            json!({"workspace_mode":"worktree","commit":oid,"branch":rec.branch,
            "base_oid":rec.resolved_base_oid,"files_changed":shown.len()+files.count(),"files":shown,
            "landing":merged.landing.as_str(),"message":merged.message}),
        )
    }
}

/// Subfolder under `<threads root>` holding per-thread private (`0700`) temp folders for
/// `shared` threads working in the project folder. Kept separate from `<threads root>/scratch`
/// (which holds `scratch`-mode threads' own folders).
const SHARED_SCRATCH_SUBDIR: &str = "temp";

/// Subfolder inside a managed worktree's scratch directory holding per-thread temp folders for
/// `shared` children working in that worktree.
const SHARED_WT_SCRATCH_SUBDIR: &str = "threads";

struct DriveGuard<'a> {
    threads: &'a Threads,
    thread_id: String,
    active: bool,
}

impl Drop for DriveGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            self.threads
                .steer_channels
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&self.thread_id);
            self.threads
                .driving
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&self.thread_id);
        }
    }
}

struct TurnWorkspaceLease<'a> {
    threads: &'a Threads,
    shared_thread_id: Option<String>,
    shared_worktree_id: Option<String>,
    worktree_id: Option<String>,
}

impl Drop for TurnWorkspaceLease<'_> {
    fn drop(&mut self) {
        if let Some(tid) = self.shared_thread_id.as_ref() {
            let remove = {
                let mut holds = self
                    .threads
                    .shared_scratch_holds
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = holds.get_mut(tid) {
                    entry.active = entry.active.saturating_sub(1);
                    if entry.active == 0 {
                        let removed = holds.remove(tid);
                        removed.and_then(|e| {
                            e.remove_pending.then_some(
                                e.worktree_id.or_else(|| self.shared_worktree_id.clone()),
                            )
                        })
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(wt_id) = remove {
                self.threads
                    .delete_shared_scratch_now(tid, wt_id.as_deref());
            }
        }
        if let Some(wt_id) = self.worktree_id.as_ref() {
            let remove_wt = {
                let mut holds = self
                    .threads
                    .worktree_holds
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = holds.get_mut(wt_id) {
                    entry.active = entry.active.saturating_sub(1);
                    if entry.active == 0 {
                        holds.remove(wt_id).is_some_and(|e| e.remove_pending)
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if remove_wt {
                self.threads.finish_deferred_worktree_removal(wt_id);
            }
        }
    }
}

fn scratch_dir_unavailable() -> ThreadsError {
    ThreadsError::conflict(
        codes::WORKSPACE,
        "this thread's scratch folder could not be made; the turn did not start",
    )
}

/// An admitted attempt waiting for its provider turn.
#[derive(Debug, Clone)]
struct AttemptIntent {
    /// `(project, project folder)` when the turn runs in the project's orch worktree: it is
    /// held for the whole turn, so it is never refreshed under the turn.
    orch: Option<(String, String)>,
    workspace_mode: String,
    worktree_id: Option<String>,
    message_id: String,
    attempt_id: String,
    ordinal: i64,
    generation: i64,
    thread_id: String,
    request: TurnRequest,
}

/// `(project, project folder)` when `path` is the orch worktree of `row`'s tree: the tree's
/// root is the project's own thread (`orch` mode) and works there.
pub(crate) fn orch_of(
    c: &Connection,
    row: &ThreadRow,
    path: Option<&str>,
) -> Result<Option<(String, String)>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let root = if row.root_thread_id == row.thread_id {
        row.clone()
    } else {
        load_thread(c, &row.root_thread_id)?
    };
    Ok(
        match (
            root.workspace_mode.as_str(),
            root.worktree_path,
            root.repo_path,
        ) {
            ("orch", Some(wt), Some(repo)) if wt == path => Some((root.project_id, repo)),
            _ => None,
        },
    )
}

pub(crate) fn guard_live(row: &ThreadRow) -> Result<()> {
    if row.cancel_fenced {
        return Err(ThreadsError::conflict(
            codes::FENCED,
            "the thread's subtree was cancelled",
        ));
    }
    if is_terminal(&row.work_state) {
        return Err(ThreadsError::conflict(
            codes::TERMINAL,
            format!("thread is `{}`; fork it to continue", row.work_state),
        ));
    }
    Ok(())
}

/// Renders the turn input from the catalog's brief template.
fn compose_input(
    r: &Resolved,
    row: &ThreadRow,
    mode: &str,
    body: &str,
    steers: &[(String, String)],
    context: &[Value],
) -> String {
    let mut ctx = String::new();
    for c in context {
        let line = match c["kind"].as_str() {
            Some("merge_back") => format!(
                "merged from {}: {}",
                c["source_thread_id"].as_str().unwrap_or(""),
                c["payload"]["summary"].as_str().unwrap_or("")
            ),
            Some("steer_mirror") => format!(
                "{} steered {}: {}",
                if c["payload"]["sender_kind"] == "agent" {
                    "peer agent"
                } else {
                    "user"
                },
                c["source_thread_id"].as_str().unwrap_or(""),
                c["payload"]["text"].as_str().unwrap_or("")
            ),
            Some("child_notice") => format!(
                "child {} {}",
                c["source_thread_id"].as_str().unwrap_or(""),
                c["payload"]["kind"].as_str().unwrap_or("")
            ),
            _ => String::new(),
        };
        if !line.is_empty() {
            ctx.push_str(&clip(&line, 600));
            ctx.push('\n');
        }
    }
    let mut input = if mode == "brief" {
        let mut vars = Map::new();
        vars.insert("role".into(), json!(row.role_id));
        vars.insert("task".into(), json!(body));
        vars.insert(
            "context".into(),
            json!(if ctx.is_empty() {
                "(fresh scoped context)".to_owned()
            } else {
                ctx.clone()
            }),
        );
        r.value["prompts"]["tasks/brief"]["body"]
            .as_str()
            .and_then(|t| config::render(t, &vars).ok())
            .unwrap_or_else(|| body.to_owned())
    } else if ctx.is_empty() {
        body.to_owned()
    } else {
        format!("{body}\n\nContext:\n{ctx}")
    };
    for (_, s) in steers {
        input.push_str("\n\n[steer] ");
        input.push_str(s);
    }
    input
}

/// Typed outputs: a summary always, plus any `documents` / review verdict the agent returned
/// as a JSON object.
fn record_outputs(
    tx: &Transaction<'_>,
    row: &ThreadRow,
    attempt: &str,
    output: &str,
) -> Result<()> {
    let ts = now();
    tx.execute(
        "INSERT INTO thread_outputs (thread_id, attempt_id, kind, payload, created_at) VALUES (?1, ?2, 'summary', ?3, ?4)",
        params![row.thread_id, attempt, json!({"text": clip(output, 2000)}).to_string(), ts],
    )?;
    let Some(obj) = tamma_workflows::ports::extract_json_object(output) else {
        return Ok(());
    };
    if let Some(docs) = obj["documents"].as_array() {
        for d in docs.iter().take(32) {
            let Some(ty) = d["type"]
                .as_str()
                .filter(|t| tamma_workflows::documents::DocumentTypeKey::parse(t).is_ok())
            else {
                continue;
            };
            let body = d.get("body").cloned().unwrap_or(Value::Null);
            tx.execute(
                "INSERT INTO thread_outputs (thread_id, attempt_id, kind, payload, created_at) VALUES (?1, ?2, 'document', ?3, ?4)",
                params![
                    row.thread_id,
                    attempt,
                    json!({
                        "type": ty,
                        "title": d["title"].as_str().map(|t| clip(t, 200)),
                        "document_id": d["document_id"].as_str().map(|t| clip(t, 128)),
                        "digest": tamma_workflows::canonical::content_digest(&body),
                        "body": body,
                    })
                    .to_string(),
                    ts
                ],
            )?;
        }
    }
    if let Some(verdict) = obj["verdict"].as_str() {
        tx.execute(
            "INSERT INTO thread_outputs (thread_id, attempt_id, kind, payload, created_at) VALUES (?1, ?2, 'review', ?3, ?4)",
            params![
                row.thread_id,
                attempt,
                json!({"verdict": clip(verdict, 40), "findings": obj.get("findings").cloned().unwrap_or(json!([]))}).to_string(),
                ts
            ],
        )?;
    }
    Ok(())
}

/// Typed document references produced by a thread.
pub(crate) fn documents_of(conn: &Connection, thread: &str) -> Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT output_id, payload FROM thread_outputs WHERE thread_id = ?1 AND kind = 'document' ORDER BY output_id",
    )?;
    let rows = stmt
        .query_map([thread], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .map(|(id, p)| {
            let v: Value = serde_json::from_str(&p).unwrap_or(Value::Null);
            json!({
                "ref": v["document_id"].as_str().map(str::to_owned).unwrap_or_else(|| format!("thread:{thread}/output/{id}")),
                "type": v["type"],
                "title": v["title"],
                "digest": v["digest"],
            })
        })
        .collect())
}

/// Full inspection view of one thread.
pub(crate) fn thread_detail(c: &Connection, id: &str) -> Result<Value> {
    let row = load_thread(c, id)?;
    let q = |sql: &str| -> Result<Vec<Value>> {
        let mut stmt = c.prepare(sql)?;
        let cols = stmt.column_count();
        let names: Vec<String> = (0..cols)
            .map(|i| stmt.column_name(i).map(str::to_owned).unwrap_or_default())
            .collect();
        let rows = stmt
            .query_map([id], |r| {
                let mut m = Map::new();
                for (i, n) in names.iter().enumerate() {
                    let v: rusqlite::types::Value = r.get(i)?;
                    let j = match v {
                        rusqlite::types::Value::Null => Value::Null,
                        rusqlite::types::Value::Integer(n) => json!(n),
                        rusqlite::types::Value::Real(f) => json!(f),
                        rusqlite::types::Value::Text(s) => {
                            if matches!(n.as_str(), "payload" | "handoff" | "detail") {
                                serde_json::from_str(&s).unwrap_or(Value::String(s))
                            } else {
                                Value::String(s)
                            }
                        }
                        rusqlite::types::Value::Blob(_) => Value::Null,
                    };
                    m.insert(n.clone(), j);
                }
                Ok(Value::Object(m))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    };
    let kids = children(c, id)?;
    Ok(json!({
        "thread": row.view(),
        "children": kids.iter().map(|k| json!({"thread_id": k.thread_id, "role_id": k.role_id, "work_state": k.work_state})).collect::<Vec<_>>(),
        "messages": q("SELECT message_id, thread_id, ordinal, mode, state, generation, attempt_id, created_at, sender_kind, sender_thread_id, sender_attempt_id, hop,(SELECT title FROM threads WHERE thread_id=sender_thread_id) AS sender_thread_title FROM thread_messages WHERE thread_id = ?1 ORDER BY ordinal")?,
        "attempts": q("SELECT attempt_id, ordinal, generation, state, provider_instance_id, model_id, requested_model, switched_from, handoff, tokens, started_at, finished_at FROM thread_attempts WHERE thread_id = ?1 ORDER BY ordinal")?,
        "notices": q("SELECT notice_id, child_thread_id, kind, payload, created_at, consumed_at FROM child_notices WHERE parent_thread_id = ?1 ORDER BY notice_id")?,
        "context": q("SELECT entry_id, kind, source_thread_id, payload, created_at FROM thread_context WHERE thread_id = ?1 ORDER BY entry_id")?,
        "outputs": q("SELECT output_id, attempt_id, kind, payload, created_at FROM thread_outputs WHERE thread_id = ?1 ORDER BY output_id")?,
        "approvals": q("SELECT approval_id, question, state, created_at, resolved_at FROM thread_approvals WHERE thread_id = ?1 ORDER BY created_at")?,
        "cleanup": q("SELECT cancel_id, outcome, detail, created_at FROM cleanup_outcomes WHERE thread_id = ?1")?,
    }))
}

impl tamma_workflows::processes::ThreadStates for crate::Threads {
    fn is_open(&self, thread_id: &str) -> std::result::Result<Option<bool>, String> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT work_state FROM threads WHERE thread_id = ?1",
                [thread_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
        .map(|state| state.map(|s| !is_terminal(&s)))
        .map_err(|e| e.message)
    }
}
