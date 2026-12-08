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
/// Directory entries a file watcher looks at per poll.
const MAX_WALK: usize = 20_000;
/// A file watcher walks its project folder at most this often.
const FILE_POLL_MS: i64 = 2 * 60_000;
/// Shortest gap between two runs of a repeating wake-up.
const WAKE_MIN_GAP_MS: i64 = 5 * 60_000;
/// Issue keys one alert firing names; the rest wait for the next poll.
const MAX_FIRE_KEYS: usize = 10;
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
        /// Take on new or changed matching issues (intake) instead of only waking Tamma.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        start_work: bool,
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

/// A fingerprint of the files a watcher matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Fingerprint {
    pub digest: String,
    pub matched: usize,
    /// The walk stopped at [`MAX_WALK`] entries. Directories are walked in name order, so a
    /// truncated walk still covers the same part of the folder every time.
    pub truncated: bool,
}

/// Fingerprint of every file under `root` matching `glob`.
pub(crate) fn fingerprint(root: &Path, glob: &str) -> Fingerprint {
    let mut entries: Vec<(String, u64, u128)> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    let mut truncated = false;
    'walk: while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<std::fs::DirEntry> = rd.flatten().collect();
        children.sort_by_key(std::fs::DirEntry::file_name);
        let mut subdirs = Vec::new();
        for entry in children {
            visited += 1;
            if visited > MAX_WALK {
                truncated = true;
                break 'walk;
            }
            let Ok(meta) = entry.metadata() else { continue };
            let path = entry.path();
            if meta.is_dir() {
                let name = entry.file_name();
                if !SKIP_DIRS.iter().any(|s| name == *s) {
                    subdirs.push(path);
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
        // Depth first, in name order.
        stack.extend(subdirs.into_iter().rev());
    }
    entries.sort();
    let mut h = Sha256::new();
    for (p, len, mtime) in &entries {
        h.update(p.as_bytes());
        h.update([0]);
        h.update(len.to_le_bytes());
        h.update(mtime.to_le_bytes());
    }
    Fingerprint {
        digest: hex::encode(h.finalize()),
        matched: entries.len(),
        truncated,
    }
}

/// How a watcher moves on after a check, written in the same transaction as its firing.
#[derive(Debug, Clone, Default)]
struct Advance {
    /// The new cursor (`None` keeps it).
    cursor: Option<Value>,
    next_at_ms: Option<i64>,
    /// The watcher is done (a one-off wake-up).
    finish: bool,
}

/// Refuses a repeating schedule that would ever run more often than every 5 minutes (the
/// exact shortest gap, not a sample of upcoming runs).
fn check_wake_gap(cron: &Cron, off: time::UtcOffset, now_ms: i64) -> Result<i64> {
    let first = cron
        .next_after(now_ms, off)
        .ok_or_else(|| WorkflowError::invalid("that schedule never runs"))?;
    if cron
        .min_gap_minutes(now_ms, off)
        .is_some_and(|gap| gap * 60_000 < WAKE_MIN_GAP_MS)
    {
        return Err(WorkflowError::invalid(
            "a repeating wake-up may run at most once every 5 minutes",
        ));
    }
    Ok(first)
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
                Some(check_wake_gap(&cron, off, now_ms)?)
            }
            WatchSpec::Wake {
                at_ms: Some(at), ..
            } => Some(*at),
            WatchSpec::Wake { .. } => {
                return Err(WorkflowError::invalid("give a cron schedule or a time"))
            }
            WatchSpec::Alert { .. } | WatchSpec::File { .. } => Some(now_ms),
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

    /// GitHub reported a change in `project_id`'s repository (the event type only, never its
    /// content): the project's GitHub issue watchers look again on the next tick instead of
    /// waiting out their interval. What they find, and whether that wakes Tamma or takes on an
    /// issue, still follows each watcher's own rules. Returns how many watchers were moved up.
    pub fn github_nudge(&self, project_id: &str) -> Result<usize> {
        stable_id("project_id", project_id)?;
        // Clean up any stale `tamma:triaging` markers Desktop set for expired cell runs before
        // watchers re-scan the project, so those issues return to untriaged without starting work.
        if let Err(e) = self.reconcile_project_triage_markers(
            project_id,
            crate::triage_markers::TriageReconcileTrigger::Nudge,
        ) {
            tracing::warn!(error = %e, "triage marker reconciliation on nudge failed");
        }
        let now_ms = self.now_ms();
        self.tx(|tx| {
            let rows: Vec<(String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT watch_id, spec FROM watchers
                     WHERE project_id = ?1 AND state = 'active' AND kind = 'alert'",
                )?;
                let rows = stmt
                    .query_map([project_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                rows
            };
            let mut moved = 0;
            for (watch_id, spec) in rows {
                let Ok(WatchSpec::Alert { query, .. }) = serde_json::from_str::<WatchSpec>(&spec)
                else {
                    continue;
                };
                if query.source != crate::issues::AlertSource::Issues
                    || query.tracker == Some(crate::issues::Tracker::Linear)
                {
                    continue;
                }
                moved += tx.execute(
                    "UPDATE watchers SET next_at_ms = ?2
                     WHERE watch_id = ?1 AND (next_at_ms IS NULL OR next_at_ms > ?2)",
                    params![watch_id, now_ms],
                )?;
            }
            Ok(moved)
        })
    }

    /// Evaluates every active watcher once. Fires wake only the watcher's own project.
    pub fn watch_tick(&self) -> Result<Value> {
        // Until the automation tutorial is finished, no watcher fires or polls anything: wake-ups
        // stay due and fire (once, late) after it is finished.
        if !self.unprompted_work_allowed()? {
            return Ok(json!({"fired": [], "held": "tutorial"}));
        }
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
                WatchSpec::File { path_glob } => self.tick_file(&w, path_glob, now_ms),
                WatchSpec::Alert {
                    query,
                    interval_minutes,
                    ..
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
        // Wake-ups that could not reach a model earlier are retried once their backoff elapses.
        let retries: Vec<(String, String)> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT message_id, project_id FROM orc_messages
                 WHERE channel = 'trigger' AND state = 'retry'
                   AND COALESCE(CAST(json_extract(body, '$.next_retry_at_ms') AS INTEGER), 0) <= ?1
                 ORDER BY seq",
            )?;
            let rows = stmt
                .query_map([now_ms], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        for (message_id, project_id) in &retries {
            self.dispatch_wake(project_id, message_id);
        }
        Ok(json!({"fired": fired}))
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
        self.wake_project(
            w,
            Some(&WakeEvent {
                source_key: format!("at:{due}"),
                count: 1,
                keys: Vec::new(),
                late,
            }),
            &Advance {
                cursor: None,
                next_at_ms: next,
                finish: next.is_none(),
            },
        )
    }

    fn tick_file(&self, w: &Watch, glob: &str, now_ms: i64) -> Result<Option<String>> {
        if w.next_at_ms.is_some_and(|n| n > now_ms) {
            return Ok(None);
        }
        let next = Some(now_ms.saturating_add(FILE_POLL_MS));
        let Some(root) = self.known_project_folder(&w.project_id)? else {
            return self.wake_project(
                w,
                None,
                &Advance {
                    cursor: None,
                    next_at_ms: next,
                    finish: false,
                },
            );
        };
        let fp = fingerprint(&root, glob);
        let previous = w.cursor["digest"].as_str().map(str::to_owned);
        let changed = previous.as_deref() != Some(fp.digest.as_str());
        // Each change gets the next generation, so returning to an earlier state of the files
        // is a change too, while a replay of the same change stays a no-op.
        let generation = w.cursor["generation"].as_u64().unwrap_or(0) + u64::from(changed);
        let cursor = json!({
            "digest": fp.digest,
            "count": fp.matched,
            "generation": generation,
            "truncated": fp.truncated,
        });
        // The first look is the baseline: watching starts from what is there now.
        let fire = (changed && previous.is_some()).then(|| WakeEvent {
            source_key: format!("files:{generation}:{}", fp.digest),
            count: fp.matched,
            keys: Vec::new(),
            late: false,
        });
        self.wake_project(
            w,
            fire.as_ref(),
            &Advance {
                cursor: Some(cursor),
                next_at_ms: next,
                finish: false,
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
        let tracker = self.issue_sources();
        let ctx = IssueContext {
            project_id: w.project_id.clone(),
            repo_path: self.known_project_folder(&w.project_id)?,
            tracked_repos: Vec::new(),
        };
        let items = match tracker.search(&ctx, query) {
            Ok(items) => items,
            Err(e) => {
                let mut cursor = w.cursor.clone();
                if !cursor.is_object() {
                    cursor = json!({});
                }
                cursor["last_error"] = json!(tamma_core::redact::sanitize(&e.message, 200));
                return self.wake_project(
                    w,
                    None,
                    &Advance {
                        cursor: Some(cursor),
                        next_at_ms: next,
                        finish: false,
                    },
                );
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
        let baseline = w.cursor["seen"].is_null();
        let changed: Vec<String> = if baseline {
            Vec::new()
        } else {
            current
                .iter()
                .filter(|(k, v)| self.alert_counts(w, &seen, k, v))
                .map(|(k, _)| k.clone())
                .collect()
        };
        // One firing names at most `MAX_FIRE_KEYS` items. The others keep their earlier
        // state in the cursor, so the next poll picks them up instead of dropping them.
        let (named, later) = changed.split_at(changed.len().min(MAX_FIRE_KEYS));
        let mut remembered = current.clone();
        for k in later {
            match seen.get(k) {
                Some(v) => remembered.insert(k.clone(), v.clone()),
                None => remembered.remove(k),
            };
        }
        let next = if later.is_empty() {
            next
        } else {
            Some(now_ms.saturating_add(ALERT_MIN_MINUTES as i64 * 60_000))
        };
        let fire = (!named.is_empty()).then(|| {
            let mut h = Sha256::new();
            for k in named {
                h.update(k.as_bytes());
                h.update([0]);
                h.update(current.get(k).map_or("", String::as_str).as_bytes());
                h.update([0]);
            }
            WakeEvent {
                source_key: format!("alert:{}", hex::encode(h.finalize())),
                count: named.len(),
                keys: named.to_vec(),
                late: false,
            }
        });
        self.wake_project(
            w,
            fire.as_ref(),
            &Advance {
                cursor: Some(json!({"seen": remembered})),
                next_at_ms: next,
                finish: false,
            },
        )
    }

    /// Whether `key` (last changed at `updated_at`) is news for alert watcher `w`.
    ///
    /// A start-work watcher reacts only to issues that newly match: Tamma's own comments
    /// change an issue's last-updated time, and must never set off another round of work.
    fn alert_counts(
        &self,
        w: &Watch,
        seen: &BTreeMap<String, String>,
        key: &str,
        updated_at: &str,
    ) -> bool {
        match &w.spec {
            WatchSpec::Alert {
                start_work: true, ..
            } => !seen.contains_key(key),
            _ => seen.get(key).map(String::as_str) != Some(updated_at),
        }
    }

    /// Moves `w` on (`advance`) and, when `fire` is given, records one wake for `w`'s project
    /// (at most once per `(watch, source_key)`), all in one transaction, so a restart can
    /// neither lose a change nor fire it twice. Then asks the host to run that project's
    /// Tamma. Returns the trigger message id when it fired.
    fn wake_project(
        &self,
        w: &Watch,
        fire: Option<&WakeEvent>,
        advance: &Advance,
    ) -> Result<Option<String>> {
        let now = self.now();
        let (start_work, repo) = match &w.spec {
            WatchSpec::Alert {
                start_work, query, ..
            } => (*start_work, query.repo.clone()),
            _ => (false, None),
        };
        let fired = self.tx(|tx| {
            let cursor = advance
                .cursor
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            let moved = tx.execute(
                "UPDATE watchers SET cursor = COALESCE(?2, cursor), next_at_ms = ?3,
                    state = CASE WHEN ?4 THEN 'finished' ELSE state END, updated_at = ?5
                 WHERE watch_id = ?1 AND state = 'active'",
                params![
                    w.watch_id,
                    cursor,
                    if advance.finish { None } else { advance.next_at_ms },
                    advance.finish,
                    now
                ],
            )?;
            let Some(e) = fire.filter(|_| moved == 1) else {
                return Ok(None);
            };
            let text = wake_text(w, e);
            let inserted = tx.execute(
                "INSERT INTO watch_fires (watch_id, source_key, fired_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO NOTHING",
                params![w.watch_id, e.source_key, now],
            )?;
            if inserted == 0 {
                return Ok(None);
            }
            // Issues a start-work watcher found are queued with the cursor that records them:
            // a restart cannot lose part of the batch.
            if start_work {
                crate::intake::enqueue_in(tx, &w.project_id, repo.as_deref(), &e.keys, &now)?;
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
                        "start_work": start_work,
                        "repo": repo,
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

    /// Hands the trigger to the host, which runs it in the background ([`Self::orc_wake`]):
    /// the ticker never waits for a model turn or for intake's tracker calls.
    pub(crate) fn dispatch_wake(&self, project_id: &str, message_id: &str) {
        let waker = crate::service::lock(&self.waker).clone();
        if let Some(waker) = waker {
            waker(project_id.to_owned(), message_id.to_owned());
        }
    }

    /// Restart hook: a trigger recorded but never started is woken now; one whose turn was
    /// cut off by the restart is marked `interrupted` (surfaced, never re-run).
    pub(crate) fn watch_recover(&self) -> Result<usize> {
        let mut cut_off = Vec::new();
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
                cut_off.push(message_id.clone());
            }
            let mut stmt = tx.prepare(
                "SELECT message_id, project_id FROM orc_messages
                 WHERE channel = 'trigger' AND state IN ('recorded', 'retry') ORDER BY seq",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })?;
        // A turn cut off never runs again: the questions it held go to the person.
        for message_id in &cut_off {
            self.release_asks_of_wake(message_id)?;
        }
        // Recorded triggers wait for the automation tutorial; finishing it starts them.
        if !self.unprompted_work_allowed()? {
            return Ok(0);
        }
        for (message_id, project_id) in &pending {
            self.dispatch_wake(project_id, message_id);
        }
        Ok(pending.len())
    }

    /// Starts the wake-ups that were recorded while the automation tutorial was unfinished.
    pub(crate) fn redeliver_recorded_triggers(&self) -> Result<usize> {
        if !self.unprompted_work_allowed()? {
            return Ok(0);
        }
        let pending: Vec<(String, String)> = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT message_id, project_id FROM orc_messages
                 WHERE channel = 'trigger' AND state IN ('recorded', 'retry') ORDER BY seq",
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
            // RFC 3339 years have four digits, so this never saturates.
            let ms = t
                .unix_timestamp()
                .saturating_mul(1000)
                .saturating_add(i64::from(t.millisecond()));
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
