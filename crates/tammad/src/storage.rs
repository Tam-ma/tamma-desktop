//! What Tamma keeps on this computer and how much room each part takes (the Storage page and
//! `tamma storage`).
//!
//! Sizes come from a registry of [`Section`]s. Each section measures its own rows and, where a
//! row is expendable, knows how to preview and clear it. The service measures in the
//! background, keeps the last report with the time it was measured, and never measures on a
//! read: `storage.report` answers from the cache (starting a measurement when there is none or
//! it is stale), `storage.refresh` starts a new one. A measurement can be cancelled (a newer
//! refresh or the daemon stopping) and stops walking within a few hundred entries.
//!
//! Durable data has no clear path at all: the event store (Tamma's long-term memory, kept
//! forever; its tables are append-only by database triggers), required blobs and an active
//! run's worktree. A section that offers nothing to clear answers every clear with
//! `STORAGE.NOT_CLEARABLE`.
//!
//! Another store plugs in by implementing [`Section`] and calling [`Storage::register`]: the
//! page and the CLI render any section from its rows.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

mod sections;
pub(crate) mod walk;

pub(crate) use sections::{shipped_sections, Locations};
use walk::{Cancelled, Usage};

/// A report older than this is measured again (in the background) when it is read.
pub(crate) const STALE_AFTER: Duration = Duration::from_secs(60 * 60);

/// The act-only event a clear records: what was cleared and how much was freed, never contents.
pub(crate) const CLEARED_EVENT: &str = "STORAGE.CLEAR.COMPLETED";

/// One line on the page: a folder, a file or a group of them.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct Row {
    /// Stable within its section (`logs`, `worktree:<id>`); a clear names it.
    pub id: String,
    /// What the row is, for the page's label (`logs`, `blobs_required`, `worktree`, …).
    pub kind: &'static str,
    /// Extra words for the label (a project's or branch's name), shown as they are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Rows with the same group are shown together under it (a project's name).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Where it lives on this computer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub bytes: u64,
    pub files: u64,
    /// Kept for good: never offered for clearing.
    pub durable: bool,
    /// The action that clears this row, when it can be cleared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clear_action: Option<&'static str>,
    /// A short state the page explains (`run_active`, `run_finished`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

impl Row {
    pub(crate) fn new(id: impl Into<String>, kind: &'static str, usage: Usage) -> Self {
        Row {
            id: id.into(),
            kind,
            label: None,
            group: None,
            path: None,
            bytes: usage.bytes,
            files: usage.files,
            durable: false,
            clear_action: None,
            note: None,
        }
    }

    pub(crate) fn at(mut self, path: &Path) -> Self {
        self.path = Some(path.display().to_string());
        self
    }

    pub(crate) fn durable(mut self) -> Self {
        self.durable = true;
        self.clear_action = None;
        self
    }

    pub(crate) fn clearable(mut self, action: &'static str) -> Self {
        self.clear_action = Some(action);
        self
    }

    pub(crate) fn labelled(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub(crate) fn grouped(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    pub(crate) fn noted(mut self, note: &'static str) -> Self {
        self.note = Some(note);
        self
    }
}

/// Whether a section has numbers yet.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SectionStatus {
    Measured,
    /// The store this section describes isn't built yet; the page shows what it will report.
    Planned,
    /// The section couldn't be measured this time (its store didn't open).
    Unavailable,
}

/// One section of the report.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct SectionReport {
    pub id: &'static str,
    pub status: SectionStatus,
    /// Tamma keeps everything here for good; nothing in it can be cleared.
    pub kept_forever: bool,
    pub bytes: u64,
    pub rows: Vec<Row>,
    /// Section-specific numbers (event counts and growth, planned fields, …).
    #[serde(skip_serializing_if = "Value::is_null")]
    pub detail: Value,
}

impl SectionReport {
    pub(crate) fn measured(id: &'static str, rows: Vec<Row>) -> Self {
        SectionReport {
            id,
            status: SectionStatus::Measured,
            kept_forever: false,
            bytes: rows.iter().map(|r| r.bytes).fold(0, u64::saturating_add),
            rows,
            detail: Value::Null,
        }
    }
}

/// What a clear will remove, shown before it runs.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ClearPlan {
    pub section: &'static str,
    pub row: String,
    /// The row's kind (`logs`, `worktree`, …): what an event says was cleared.
    pub kind: &'static str,
    pub action: &'static str,
    /// The paths that will be removed (local only: never in an event).
    pub paths: Vec<String>,
    pub bytes: u64,
    pub files: u64,
}

/// What a clear removed.
#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq, Eq)]
pub(crate) struct Freed {
    pub bytes: u64,
    pub items: u64,
}

/// Why a clear was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ClearError {
    /// No such section or row.
    Unknown(String),
    /// The row is durable or the section offers no clear.
    NotClearable(String),
    /// The row belongs to something still running (an active run's worktree).
    Active(String),
    Failed(String),
}

impl ClearError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            ClearError::Unknown(_) => "STORAGE.UNKNOWN_TARGET",
            ClearError::NotClearable(_) => "STORAGE.NOT_CLEARABLE",
            ClearError::Active(_) => "STORAGE.ACTIVE",
            ClearError::Failed(_) => "STORAGE.CLEAR_FAILED",
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            ClearError::Unknown(m)
            | ClearError::NotClearable(m)
            | ClearError::Active(m)
            | ClearError::Failed(m) => m,
        }
    }
}

/// One part of what Tamma keeps.
pub(crate) trait Section: Send + Sync + std::fmt::Debug {
    fn id(&self) -> &'static str;

    /// Measures every row. Walks check `cancel` and stop early when it is set.
    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled>;

    /// What clearing `row` would remove. Sections with nothing to clear keep the default.
    fn plan(&self, row: &str) -> Result<ClearPlan, ClearError> {
        Err(not_clearable(self.id(), row))
    }

    /// Clears what `plan` named, checking again that it may go.
    fn clear(&self, plan: &ClearPlan) -> Result<Freed, ClearError> {
        Err(not_clearable(self.id(), &plan.row))
    }
}

pub(crate) fn not_clearable(section: &str, row: &str) -> ClearError {
    ClearError::NotClearable(format!(
        "`{section}/{row}` is kept by Tamma and can't be cleared"
    ))
}

/// The whole report.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub(crate) struct Report {
    pub measured_at: String,
    /// How long the measurement took.
    pub took_ms: u64,
    pub total_bytes: u64,
    pub sections: Vec<SectionReport>,
}

#[derive(Debug, Default)]
struct Cache {
    report: Option<(Report, Instant)>,
    /// The running measurement's cancel flag.
    running: Option<Arc<AtomicBool>>,
    /// Bumped by every refresh: a measurement only stores its report while it is current.
    generation: u64,
}

/// The registry of sections and the cached report.
#[derive(Debug, Default)]
pub(crate) struct Storage {
    sections: Mutex<Vec<Arc<dyn Section>>>,
    cache: Mutex<Cache>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Storage {
    /// The shipped sections over the daemon's own state root, store, workspace and workflows.
    pub(crate) fn for_state(state: &crate::ipc::router::ServerState) -> Arc<Self> {
        let workflows = state.workflows.clone();
        let agent_pids = state.agent_pids.clone();
        let loc = Locations {
            root: state.state_root.path().to_path_buf(),
            store: state.store.clone(),
            workspace: state.workspace.clone(),
            // Without the workflows database no run is known to be finished: nothing that a
            // run owns can be cleared.
            finished: Arc::new(move || {
                workflows
                    .as_ref()
                    .map(|w| w.finished_run_ids())
                    .unwrap_or_default()
            }),
            agents_busy: Arc::new(move || !agent_pids.snapshot().is_empty()),
        };
        let storage = Arc::new(Storage::default());
        for section in shipped_sections(&loc) {
            storage.register(section);
        }
        storage
    }

    /// Adds a section (another store's), replacing one with the same id.
    pub(crate) fn register(&self, section: Arc<dyn Section>) {
        let mut sections = lock(&self.sections);
        sections.retain(|s| s.id() != section.id());
        sections.push(section);
    }

    fn section(&self, id: &str) -> Option<Arc<dyn Section>> {
        lock(&self.sections).iter().find(|s| s.id() == id).cloned()
    }

    /// Measures every section now, on this thread.
    pub(crate) fn measure(&self, cancel: &AtomicBool) -> Result<Report, Cancelled> {
        let started = Instant::now();
        let sections = lock(&self.sections).clone();
        let mut out = Vec::with_capacity(sections.len());
        for s in sections {
            out.push(s.measure(cancel)?);
        }
        Ok(Report {
            measured_at: tamma_core::now_rfc3339(),
            took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            total_bytes: out.iter().map(|s| s.bytes).fold(0, u64::saturating_add),
            sections: out,
        })
    }

    /// The cached report and whether a measurement is running. Starts one (through `spawn`)
    /// when there is no report or it is older than [`STALE_AFTER`].
    pub(crate) fn report(self: &Arc<Self>, spawn: impl FnOnce(Box<dyn FnOnce() + Send>)) -> Value {
        let (report, stale, running) = {
            let cache = lock(&self.cache);
            let stale = cache
                .report
                .as_ref()
                .is_none_or(|(_, at)| at.elapsed() >= STALE_AFTER);
            (
                cache.report.as_ref().map(|(r, _)| r.clone()),
                stale,
                cache.running.is_some(),
            )
        };
        let measuring = if stale && !running {
            self.start(false, spawn)
        } else {
            running
        };
        json!({"report": report, "measuring": measuring})
    }

    /// Starts a measurement through `spawn`. With `restart`, a running one is cancelled and
    /// replaced; without it, a running one is kept. Returns `true` (a measurement is running).
    pub(crate) fn start(
        self: &Arc<Self>,
        restart: bool,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    ) -> bool {
        let (flag, generation) = {
            let mut cache = lock(&self.cache);
            if let Some(running) = &cache.running {
                if !restart {
                    return true;
                }
                running.store(true, Ordering::Relaxed);
            }
            cache.generation += 1;
            let flag = Arc::new(AtomicBool::new(false));
            cache.running = Some(flag.clone());
            (flag, cache.generation)
        };
        let this = self.clone();
        spawn(Box::new(move || {
            let result = this.measure(&flag);
            let mut cache = lock(&this.cache);
            if cache.generation != generation {
                return;
            }
            cache.running = None;
            if let Ok(report) = result {
                cache.report = Some((report, Instant::now()));
            }
        }));
        true
    }

    /// Cancels a running measurement (the daemon is stopping).
    pub(crate) fn cancel(&self) {
        let mut cache = lock(&self.cache);
        if let Some(running) = cache.running.take() {
            running.store(true, Ordering::Relaxed);
        }
        cache.generation += 1;
    }

    /// What clearing `section/row` would remove.
    pub(crate) fn plan(&self, section: &str, row: &str) -> Result<ClearPlan, ClearError> {
        self.section(section)
            .ok_or_else(|| ClearError::Unknown(format!("no storage section `{section}`")))?
            .plan(row)
    }

    /// Clears `section/row`, records the act-only [`CLEARED_EVENT`] (by `person` or `policy`)
    /// and starts a fresh measurement through `spawn`.
    pub(crate) fn clear_and_record(
        self: &Arc<Self>,
        store: &tamma_store::Store,
        section: &str,
        row: &str,
        by: &str,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    ) -> Result<Value, ClearError> {
        let (plan, freed) = self.clear(section, row)?;
        crate::ipc::record_event(store, CLEARED_EVENT, cleared_payload(&plan, freed, by), &[]);
        self.start(true, spawn);
        Ok(json!({
            "action": plan.action,
            "section": plan.section,
            "row": plan.row,
            "bytes_freed": freed.bytes,
            "items_removed": freed.items,
        }))
    }

    /// Clears `section/row`. The plan is made again here, so a clear removes what is there
    /// now, under the same rules as its preview.
    fn clear(&self, section: &str, row: &str) -> Result<(ClearPlan, Freed), ClearError> {
        let s = self
            .section(section)
            .ok_or_else(|| ClearError::Unknown(format!("no storage section `{section}`")))?;
        let plan = s.plan(row)?;
        let freed = s.clear(&plan)?;
        Ok((plan, freed))
    }
}

/// The act-only payload of [`CLEARED_EVENT`]: the action, the section and row kind, and
/// counts. Never a path or a file's contents.
fn cleared_payload(plan: &ClearPlan, freed: Freed, by: &str) -> Value {
    json!({
        "action": plan.action,
        "section": plan.section,
        "kind": plan.kind,
        "bytes_freed": freed.bytes,
        "items_removed": freed.items,
        "by": by,
    })
}

#[cfg(test)]
#[path = "storage/tests.rs"]
mod tests;
