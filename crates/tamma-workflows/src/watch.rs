//! Durable per-project watchers and wake-ups (Tamma's built-in `watch.*` / `wake.schedule`
//! tools).
//!
//! A watcher belongs to exactly one project and lives in the workflow database (schema 5), so
//! it survives restarts. Three kinds:
//!
//! * `file` — a path glob inside the project folder, polled by fingerprint (path, size, mtime);
//! * `alert` — an issue query or alert source, polled through the [`IssueTracker`] port at the
//!   watcher's interval;
//! * `wake` — a 5-field cron (UTC or a fixed offset) or a one-off time.
//!
//! [`Workflows::watch_tick`] evaluates them. Nothing here runs a model: a quiet project costs
//! a fingerprint or an API poll, never a turn. When a watcher fires, [`Workflows::wake_project`]
//! records one metadata-only `trigger` message for **that project only** (deduplicated by
//! `(watch, source_key)` in `watch_fires`, so a restart never fires twice for one change),
//! emits `ORC.TRIGGER.RECEIVED` and asks the host's [`Waker`] to run that project's Tamma.
//! A trigger whose turn was interrupted by a restart is surfaced, never re-run.
//!
//! [`IssueTracker`]: crate::issues::IssueTracker

use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::sync::Arc;

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::issues::{AlertQuery, IssueContext};
use crate::orc::{ensure_orc, record_message, OrcMessage};
use crate::schedule::{parse_offset, Cron};
use crate::service::{new_id, rfc3339_ms, stable_id, Workflows};

/// Asks the host to run `project_id`'s Tamma for the trigger message `message_id`.
pub type Waker = Arc<dyn Fn(String, String) + Send + Sync>;

/// Active watchers per project.
pub const MAX_WATCHERS_PER_PROJECT: i64 = 50;
/// Files a file watcher fingerprints per poll.
const MAX_WALK: usize = 20_000;
/// Alert poll interval bounds (minutes).
const ALERT_MIN_MINUTES: u64 = 5;
const ALERT_MAX_MINUTES: u64 = 24 * 60;
const ALERT_DEFAULT_MINUTES: u64 = 15;
/// Keys remembered per alert watcher.
const MAX_ALERT_KEYS: usize = 500;
/// Directories a file watcher never descends into.
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", ".tamma"];

/// A watcher's kind-specific definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WatchSpec {
    File {
        path_glob: String,
    },
    Alert {
        query: AlertQuery,
        interval_minutes: u64,
    },
    Wake {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cron: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tz: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_ms: Option<i64>,
    },
}

impl WatchSpec {
    pub fn kind(&self) -> &'static str {
        match self {
            WatchSpec::File { .. } => "file",
            WatchSpec::Alert { .. } => "alert",
            WatchSpec::Wake { .. } => "wake",
        }
    }
}

/// Wildcard matching by dynamic programming: `O(|p| × |s|)` comparisons, so no pattern can
/// cause exponential backtracking. `is_star` items match any run (including empty).
fn wildcard<P, S>(
    p: &[P],
    s: &[S],
    is_star: impl Fn(&P) -> bool,
    eq: impl Fn(&P, &S) -> bool,
) -> bool {
    let m = s.len();
    // `next[j]`: the pattern suffix after the current item matches `s[j..]`.
    let mut next = vec![false; m + 1];
    next[m] = true;
    for item in p.iter().rev() {
        let mut cur = vec![false; m + 1];
        for j in (0..=m).rev() {
            cur[j] = if is_star(item) {
                next[j] || (j < m && cur[j + 1])
            } else {
                j < m && eq(item, &s[j]) && next[j + 1]
            };
        }
        next = cur;
    }
    next[0]
}

/// Matches `path` (relative, `/`-separated) against a glob with `*`, `?` and `**`.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let seg = |p: &str, s: &str| {
        wildcard(
            p.as_bytes(),
            s.as_bytes(),
            |c| *c == b'*',
            |a, b| *a == b'?' || a == b,
        )
    };
    let p: Vec<&str> = pattern.split('/').filter(|x| !x.is_empty()).collect();
    let s: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
    wildcard(&p, &s, |x| *x == "**", |a, b| seg(a, b))
}

/// Validates a project-relative glob: no absolute paths, no `..`, bounded.
pub(crate) fn validate_glob(glob: &str) -> Result<String> {
    let g = glob.trim().replace('\\', "/");
    let bad = |why: &str| WorkflowError::invalid(format!("`path_glob` {why}"));
    if g.is_empty() || g.len() > 256 || g.chars().any(char::is_control) {
        return Err(bad("must be 1–256 printable characters"));
    }
    if g.starts_with('/') || Path::new(&g).has_root() || g.contains(':') {
        return Err(bad("must be relative to the project folder"));
    }
    if Path::new(&g)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(bad("must stay inside the project folder"));
    }
    Ok(g)
}

/// Fingerprint of every file under `root` matching `glob`: `(digest, matched)`.
pub(crate) fn fingerprint(root: &Path, glob: &str) -> (String, usize) {
    let mut entries: Vec<(String, u64, u128)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            visited += 1;
            if visited > MAX_WALK {
                break;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let path = entry.path();
            if meta.is_dir() {
                let name = entry.file_name();
                if !SKIP_DIRS.iter().any(|s| name == *s) {
                    stack.push(path);
                }
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if glob_match(glob, &rel) {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                entries.push((rel, meta.len(), mtime));
            }
        }
    }
    entries.sort();
    let mut h = Sha256::new();
    for (p, len, mtime) in &entries {
        h.update(p.as_bytes());
        h.update([0]);
        h.update(len.to_le_bytes());
        h.update(mtime.to_le_bytes());
    }
    (hex::encode(h.finalize()), entries.len())
}

/// A stored watcher.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Watch {
    pub watch_id: String,
    pub project_id: String,
    pub kind: String,
    pub spec: WatchSpec,
    pub label: String,
    pub state: String,
    pub created_by: String,
    #[serde(skip)]
    pub cursor: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_at: Option<String>,
    #[serde(skip)]
    pub next_at_ms: Option<i64>,
    pub fires: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_fired_at: Option<String>,
    pub created_at: String,
}

const SELECT_WATCH: &str = "SELECT watch_id, project_id, kind, spec, label, state, created_by,
    cursor, next_at_ms, fires, last_fired_at, created_at FROM watchers";

fn row_to_watch(r: &rusqlite::Row<'_>) -> rusqlite::Result<Watch> {
    let spec: String = r.get(3)?;
    let cursor: Option<String> = r.get(7)?;
    let next_at_ms: Option<i64> = r.get(8)?;
    Ok(Watch {
        watch_id: r.get(0)?,
        project_id: r.get(1)?,
        kind: r.get(2)?,
        spec: serde_json::from_str(&spec).unwrap_or(WatchSpec::Wake {
            cron: None,
            tz: None,
            at_ms: None,
        }),
        label: r.get(4)?,
        state: r.get(5)?,
        created_by: r.get(6)?,
        cursor: cursor
            .and_then(|c| serde_json::from_str(&c).ok())
            .unwrap_or(Value::Null),
        next_at: next_at_ms.map(rfc3339_ms),
        next_at_ms,
        fires: r.get(9)?,
        last_fired_at: r.get(10)?,
        created_at: r.get(11)?,
    })
}

fn load_watch(conn: &Connection, project_id: &str, watch_id: &str) -> Result<Watch> {
    conn.query_row(
        &format!("{SELECT_WATCH} WHERE watch_id = ?1 AND project_id = ?2"),
        params![watch_id, project_id],
        row_to_watch,
    )
    .optional()?
    .ok_or_else(|| {
        WorkflowError::not_found(format!("watcher {watch_id} not found in this project"))
    })
}

/// A short, non-secret label (bounded and redacted).
pub(crate) fn plain_label(raw: &str) -> String {
    let one_line: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    tamma_core::redact::sanitize(&one_line, 120)
}

/// What a fired watcher tells Tamma: metadata only (kind, label, counts, keys), never file
/// contents, issue text or credentials.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WakeEvent {
    pub source_key: String,
    pub count: usize,
    pub keys: Vec<String>,
    pub late: bool,
}

fn wake_text(w: &Watch, e: &WakeEvent) -> String {
    match w.kind.as_str() {
        "file" => format!(
            "Files matching \"{}\" changed ({} matching now).",
            w.label, e.count
        ),
        "alert" if e.keys.is_empty() => format!("\"{}\" changed ({} items).", w.label, e.count),
        "alert" => format!(
            "\"{}\" changed: {} ({} items).",
            w.label,
            e.keys.join(", "),
            e.count
        ),
        _ if e.late => format!("Scheduled wake-up \"{}\" (late after a restart).", w.label),
        _ => format!("Scheduled wake-up \"{}\".", w.label),
    }
}

impl Workflows {
    /// Installs the host's waker (the daemon runs the woken project's turn in the background).
    pub fn set_waker(&self, waker: Waker) {
        *crate::service::lock(&self.waker) = Some(waker);
    }

    /// Creates one watcher for `project_id` (already governed by the caller).
    pub(crate) fn watch_create(
        &self,
        project_id: &str,
        spec: WatchSpec,
        label: &str,
        created_by: &str,
    ) -> Result<Watch> {
        stable_id("project_id", project_id)?;
        let now = self.now();
        let now_ms = self.now_ms();
        let next_at_ms = match &spec {
            WatchSpec::Wake {
                cron: Some(expr),
                tz,
                ..
            } => {
                let cron = Cron::parse(expr).map_err(WorkflowError::invalid)?;
                let off =
                    parse_offset(tz.as_deref().unwrap_or("UTC")).map_err(WorkflowError::invalid)?;
                Some(
                    cron.next_after(now_ms, off)
                        .ok_or_else(|| WorkflowError::invalid("that schedule never runs"))?,
                )
            }
            WatchSpec::Wake {
                at_ms: Some(at), ..
            } => Some(*at),
            WatchSpec::Wake { .. } => {
                return Err(WorkflowError::invalid("give a cron schedule or a time"))
            }
            WatchSpec::Alert { .. } => Some(now_ms),
            WatchSpec::File { .. } => None,
        };
        let label = plain_label(label);
        let watch_id = format!("watch-{}", new_id());
        self.tx(|tx| {
            let active: i64 = tx.query_row(
                "SELECT COUNT(*) FROM watchers WHERE project_id = ?1 AND state = 'active'",
                [project_id],
                |r| r.get(0),
            )?;
            if active >= MAX_WATCHERS_PER_PROJECT {
                return Err(WorkflowError::invalid(format!(
                    "this project already has {MAX_WATCHERS_PER_PROJECT} watchers; cancel one first"
                )));
            }
            tx.execute(
                "INSERT INTO watchers (watch_id, project_id, kind, spec, label, state, created_by,
                    cursor, next_at_ms, fires, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, NULL, ?7, 0, ?8, ?8)",
                params![
                    watch_id,
                    project_id,
                    spec.kind(),
                    serde_json::to_string(&spec)?,
                    label,
                    created_by,
                    next_at_ms,
                    now
                ],
            )?;
            ev(
                "ORC.WATCH.CREATED",
                json!({"projectId": project_id, "watchId": watch_id, "kind": spec.kind(), "label": label}),
            )
            .tag("projectId", project_id)
            .tag("watchId", &watch_id)
            .emit(tx)?;
            load_watch(tx, project_id, &watch_id)
        })
    }

    /// This project's active watchers (and the last 20 finished or cancelled ones).
    pub(crate) fn watch_list_for(&self, project_id: &str) -> Result<Value> {
        stable_id("project_id", project_id)?;
        self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{SELECT_WATCH} WHERE project_id = ?1 AND state = 'active' ORDER BY created_at, watch_id"
            ))?;
            let active = stmt
                .query_map([project_id], row_to_watch)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut stmt = c.prepare(&format!(
                "{SELECT_WATCH} WHERE project_id = ?1 AND state != 'active' ORDER BY updated_at DESC LIMIT 20"
            ))?;
            let ended = stmt
                .query_map([project_id], row_to_watch)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({"project_id": project_id, "watchers": active, "ended": ended}))
        })
    }

    /// Cancels one of this project's watchers. Another project's watcher is "not found".
    pub(crate) fn watch_cancel_for(
        &self,
        project_id: &str,
        watch_id: &str,
        by: &str,
    ) -> Result<Value> {
        stable_id("watch_id", watch_id)?;
        let now = self.now();
        self.tx(|tx| {
            let w = load_watch(tx, project_id, watch_id)?;
            if w.state == "active" {
                tx.execute(
                    "UPDATE watchers SET state = 'cancelled', next_at_ms = NULL, updated_at = ?2 WHERE watch_id = ?1",
                    params![watch_id, now],
                )?;
                ev(
                    "ORC.WATCH.CANCELLED",
                    json!({"projectId": project_id, "watchId": watch_id, "kind": w.kind, "by": by}),
                )
                .tag("projectId", project_id)
                .tag("watchId", watch_id)
                .emit(tx)?;
            }
            Ok(json!({"watch": load_watch(tx, project_id, watch_id)?}))
        })
    }

    /// Evaluates every active watcher once. Fires wake only the watcher's own project.
    pub fn watch_tick(&self) -> Result<Value> {
        let now_ms = self.now_ms();
        let watchers = self.read(|c| {
            let mut stmt = c.prepare(&format!(
                "{SELECT_WATCH} WHERE state = 'active' ORDER BY project_id, watch_id"
            ))?;
            let rows = stmt
                .query_map([], row_to_watch)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        let mut fired = Vec::new();
        for w in watchers {
            let outcome = match &w.spec {
                WatchSpec::Wake { .. } => self.tick_wake(&w, now_ms),
                WatchSpec::File { path_glob } => self.tick_file(&w, path_glob),
                WatchSpec::Alert {
                    query,
                    interval_minutes,
                } => self.tick_alert(&w, query, *interval_minutes, now_ms),
            };
            match outcome {
                Ok(Some(message_id)) => fired.push(
                    json!({"watch_id": w.watch_id, "project_id": w.project_id, "message_id": message_id}),
                ),
                Ok(None) => {}
                Err(e) => tracing::warn!(watch = %w.watch_id, error = %e, "watcher check failed"),
            }
        }
        Ok(json!({"fired": fired}))
    }

    fn set_cursor(&self, w: &Watch, cursor: &Value, next_at_ms: Option<i64>) -> Result<()> {
        let now = self.now();
        self.tx(|tx| {
            tx.execute(
                "UPDATE watchers SET cursor = ?2, next_at_ms = ?3, updated_at = ?4 WHERE watch_id = ?1 AND state = 'active'",
                params![w.watch_id, serde_json::to_string(cursor)?, next_at_ms, now],
            )?;
            Ok(())
        })
    }

    fn tick_wake(&self, w: &Watch, now_ms: i64) -> Result<Option<String>> {
        let Some(due) = w.next_at_ms.filter(|d| *d <= now_ms) else {
            return Ok(None);
        };
        let WatchSpec::Wake { cron, tz, .. } = &w.spec else {
            return Ok(None);
        };
        // Missed times collapse into one late wake-up (never a burst after a restart).
        let late = now_ms - due > self.cfg.limits.misfire_grace_ms;
        let next = match cron {
            Some(expr) => {
                let cron = Cron::parse(expr).map_err(WorkflowError::invalid)?;
                let off =
                    parse_offset(tz.as_deref().unwrap_or("UTC")).map_err(WorkflowError::invalid)?;
                cron.next_after(now_ms, off)
            }
            None => None,
        };
        let fired = self.wake_project(
            w,
            &WakeEvent {
                source_key: format!("at:{due}"),
                count: 1,
                keys: Vec::new(),
                late,
            },
        )?;
        let now = self.now();
        self.tx(|tx| {
            if next.is_some() {
                tx.execute(
                    "UPDATE watchers SET next_at_ms = ?2, updated_at = ?3 WHERE watch_id = ?1 AND state = 'active'",
                    params![w.watch_id, next, now],
                )?;
            } else {
                tx.execute(
                    "UPDATE watchers SET state = 'finished', next_at_ms = NULL, updated_at = ?2 WHERE watch_id = ?1 AND state = 'active'",
                    params![w.watch_id, now],
                )?;
            }
            Ok(())
        })?;
        Ok(fired)
    }

    fn tick_file(&self, w: &Watch, glob: &str) -> Result<Option<String>> {
        let Some(root) = self.known_project_folder(&w.project_id)? else {
            return Ok(None);
        };
        let (digest, count) = fingerprint(&root, glob);
        let previous = w.cursor["digest"].as_str().map(str::to_owned);
        if previous.as_deref() == Some(digest.as_str()) {
            return Ok(None);
        }
        self.set_cursor(w, &json!({"digest": digest, "count": count}), None)?;
        // The first look is the baseline: watching starts from what is there now.
        if previous.is_none() {
            return Ok(None);
        }
        self.wake_project(
            w,
            &WakeEvent {
                source_key: format!("files:{digest}"),
                count,
                keys: Vec::new(),
                late: false,
            },
        )
    }

    fn tick_alert(
        &self,
        w: &Watch,
        query: &AlertQuery,
        interval_minutes: u64,
        now_ms: i64,
    ) -> Result<Option<String>> {
        if w.next_at_ms.is_some_and(|n| n > now_ms) {
            return Ok(None);
        }
        let interval_ms =
            i64::try_from(interval_minutes.saturating_mul(60_000)).unwrap_or(i64::MAX);
        let next = Some(now_ms.saturating_add(interval_ms));
        let tracker = self.issue_tracker();
        let ctx = IssueContext {
            project_id: w.project_id.clone(),
            repo_path: self.known_project_folder(&w.project_id)?,
        };
        let items = match tracker.search(&ctx, query) {
            Ok(items) => items,
            Err(e) => {
                let mut cursor = w.cursor.clone();
                if !cursor.is_object() {
                    cursor = json!({});
                }
                cursor["last_error"] = json!(tamma_core::redact::sanitize(&e.message, 200));
                self.set_cursor(w, &cursor, next)?;
                return Ok(None);
            }
        };
        let seen: BTreeMap<String, String> = w.cursor["seen"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let current: BTreeMap<String, String> = items
            .iter()
            .take(MAX_ALERT_KEYS)
            .map(|i| (i.key.clone(), i.updated_at.clone()))
            .collect();
        let changed: Vec<String> = current
            .iter()
            .filter(|(k, v)| seen.get(*k) != Some(*v))
            .map(|(k, _)| k.clone())
            .collect();
        let baseline = w.cursor["seen"].is_null();
        self.set_cursor(w, &json!({"seen": current}), next)?;
        if baseline || changed.is_empty() {
            return Ok(None);
        }
        let mut h = Sha256::new();
        for k in &changed {
            h.update(k.as_bytes());
            h.update([0]);
            h.update(current.get(k).map_or("", String::as_str).as_bytes());
            h.update([0]);
        }
        let keys: Vec<String> = changed.iter().take(10).cloned().collect();
        self.wake_project(
            w,
            &WakeEvent {
                source_key: format!("alert:{}", hex::encode(h.finalize())),
                count: changed.len(),
                keys,
                late: false,
            },
        )
    }

    /// Records one wake for `w`'s project (at most once per `(watch, source_key)`) and asks
    /// the host to run that project's Tamma. Returns the trigger message id when it fired.
    pub(crate) fn wake_project(&self, w: &Watch, e: &WakeEvent) -> Result<Option<String>> {
        let now = self.now();
        let text = wake_text(w, e);
        let fired = self.tx(|tx| {
            let inserted = tx.execute(
                "INSERT INTO watch_fires (watch_id, source_key, fired_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO NOTHING",
                params![w.watch_id, e.source_key, now],
            )?;
            if inserted == 0 {
                return Ok(None);
            }
            let orc_id = ensure_orc(tx, &w.project_id, &now)?;
            let message_id = record_message(
                tx,
                &OrcMessage {
                    channel: "trigger",
                    direction: "inbound",
                    project_id: &w.project_id,
                    kind: "wake",
                    body: json!({
                        "text": text,
                        "watch_id": w.watch_id,
                        "watch_kind": w.kind,
                        "label": w.label,
                        "count": e.count,
                        "keys": e.keys,
                        "late": e.late,
                    }),
                    correlation_id: Some(&w.watch_id),
                    causation_id: None,
                },
                &now,
            )?;
            tx.execute(
                "UPDATE watch_fires SET message_id = ?3 WHERE watch_id = ?1 AND source_key = ?2",
                params![w.watch_id, e.source_key, message_id],
            )?;
            tx.execute(
                "UPDATE watchers SET fires = fires + 1, last_fired_at = ?2, updated_at = ?2 WHERE watch_id = ?1",
                params![w.watch_id, now],
            )?;
            ev(
                "ORC.TRIGGER.RECEIVED",
                json!({
                    "projectId": w.project_id,
                    "orcId": orc_id,
                    "watchId": w.watch_id,
                    "kind": w.kind,
                    "label": w.label,
                    "count": e.count,
                    "messageId": message_id,
                    "late": e.late,
                }),
            )
            .tag("projectId", &w.project_id)
            .tag("orcId", &orc_id)
            .tag("watchId", &w.watch_id)
            .emit(tx)?;
            Ok(Some(message_id))
        })?;
        if let Some(message_id) = &fired {
            self.dispatch_wake(&w.project_id, message_id);
        }
        Ok(fired)
    }

    fn dispatch_wake(&self, project_id: &str, message_id: &str) {
        let waker = crate::service::lock(&self.waker).clone();
        if let Some(waker) = waker {
            waker(project_id.to_owned(), message_id.to_owned());
        }
    }

    /// Restart hook: a trigger recorded but never started is woken now; one whose turn was
    /// cut off by the restart is marked `interrupted` (surfaced, never re-run).
    pub(crate) fn watch_recover(&self) -> Result<usize> {
        let pending: Vec<(String, String)> = self.tx(|tx| {
            let interrupted: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT message_id, project_id FROM orc_messages WHERE channel = 'trigger' AND state = 'waking'",
                )?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                rows
            };
            for (message_id, project_id) in &interrupted {
                tx.execute(
                    "UPDATE orc_messages SET state = 'interrupted' WHERE message_id = ?1",
                    [message_id],
                )?;
                ev(
                    "ORC.TRIGGER.INTERRUPTED",
                    json!({"projectId": project_id, "messageId": message_id}),
                )
                .tag("projectId", project_id)
                .emit(tx)?;
            }
            let mut stmt = tx.prepare(
                "SELECT message_id, project_id FROM orc_messages WHERE channel = 'trigger' AND state = 'recorded' ORDER BY seq",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        for (message_id, project_id) in &pending {
            self.dispatch_wake(project_id, message_id);
        }
        Ok(pending.len())
    }
}

/// Parses a one-off time: RFC 3339, or minutes from now.
pub(crate) fn one_off_at(at: Option<&str>, in_minutes: Option<u64>, now_ms: i64) -> Result<i64> {
    match (at, in_minutes) {
        (Some(at), None) => {
            let t = time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339)
                .map_err(|_| {
                    WorkflowError::invalid(
                        "`at` must be an RFC 3339 time such as 2026-12-02T09:00:00Z",
                    )
                })?;
            let ms = i64::try_from(t.unix_timestamp_nanos() / 1_000_000)
                .map_err(|_| WorkflowError::invalid("`at` is out of range"))?;
            if ms <= now_ms {
                return Err(WorkflowError::invalid("`at` must be in the future"));
            }
            if ms - now_ms > 366 * 24 * 3_600_000 {
                return Err(WorkflowError::invalid("`at` must be within a year"));
            }
            Ok(ms)
        }
        (None, Some(m)) if (1..=366 * 24 * 60).contains(&m) => {
            Ok(now_ms + i64::try_from(m).unwrap_or(1) * 60_000)
        }
        (None, Some(_)) => Err(WorkflowError::invalid(
            "`in_minutes` must be between 1 and 527040",
        )),
        _ => Err(WorkflowError::invalid(
            "give exactly one of `cron`, `at` or `in_minutes`",
        )),
    }
}

/// Clamps an alert poll interval to the supported range.
pub(crate) fn alert_interval(minutes: Option<u64>) -> u64 {
    minutes
        .unwrap_or(ALERT_DEFAULT_MINUTES)
        .clamp(ALERT_MIN_MINUTES, ALERT_MAX_MINUTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_like_a_shell_with_double_star() {
        assert!(glob_match("src/*.rs", "src/lib.rs"));
        assert!(!glob_match("src/*.rs", "src/a/lib.rs"));
        assert!(glob_match("src/**/*.rs", "src/a/b/lib.rs"));
        assert!(glob_match("src/**/*.rs", "src/lib.rs"));
        assert!(glob_match("**", "anything/at/all"));
        assert!(glob_match("docs/?.md", "docs/a.md"));
        assert!(!glob_match("docs/?.md", "docs/ab.md"));
        assert!(glob_match("Cargo.toml", "Cargo.toml"));
        // Pathological patterns finish quickly (no exponential backtracking).
        let started = std::time::Instant::now();
        let stars = "*a".repeat(60);
        assert!(!glob_match(&format!("{stars}b"), &"a".repeat(200)));
        let deep = "**/".repeat(40);
        assert!(!glob_match(&format!("{deep}x"), &"a/".repeat(100)));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn globs_stay_inside_the_project() {
        assert!(validate_glob("src/**/*.rs").is_ok());
        for bad in ["/etc/passwd", "../x", "a/../../b", "", "C:\\x"] {
            assert!(validate_glob(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn one_off_times_are_bounded() {
        let now = 1_000_000;
        assert_eq!(one_off_at(None, Some(5), now).unwrap(), now + 300_000);
        assert!(one_off_at(None, Some(0), now).is_err());
        assert!(one_off_at(Some("1970-01-01T00:00:00Z"), None, now).is_err());
        assert!(one_off_at(Some("x"), None, now).is_err());
        assert!(one_off_at(None, None, now).is_err());
        assert_eq!(alert_interval(Some(1)), ALERT_MIN_MINUTES);
        assert_eq!(alert_interval(None), ALERT_DEFAULT_MINUTES);
    }
}
