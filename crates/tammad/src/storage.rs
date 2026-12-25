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
//! forever; its tables are append-only by database triggers), attachments and an active run's
//! worktree. A section that offers nothing to clear answers every clear with
//! `STORAGE.NOT_CLEARABLE`.
//!
//! A clear is two steps. The preview lists exactly what would go and returns a token; the clear
//! names that token and removes only those items, and only those still allowed to go at that
//! moment (anything newly eligible needs a new preview). The check and the delete run inside
//! [`Gates`]: no run, thread or agent can start between them. Each item it acts on is recorded
//! as [`act_events::STORAGE_CLEARED`] (its path, what it freed, who allowed it). A clear goes on
//! past an item it can't remove and records [`CLEARED_EVENT`] with what was freed and how many
//! items failed.
//!
//! Another store plugs in by implementing [`Section`] and calling [`Storage::register`]: the
//! page and the CLI render any section from its rows.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};
use tamma_core::{act_events, EventType, NewEvent};
use tamma_store::AppendRequest;
use tamma_workflows::EndedRuns;

pub(crate) mod caches;
pub(crate) mod disk;
mod sections;
pub(crate) mod walk;

pub(crate) use sections::{shipped_sections, Locations};
use walk::{Cancelled, Usage};

/// A report older than this is measured again (in the background) when it is read.
pub(crate) const STALE_AFTER: Duration = Duration::from_secs(60 * 60);

/// The act-only event a clear records: what was cleared and how much was freed, never contents.
pub(crate) const CLEARED_EVENT: &str = "STORAGE.CLEAR.COMPLETED";

/// A preview can be confirmed for this long; after that the clear asks for a new one.
pub(crate) const PREVIEW_TTL: Duration = Duration::from_secs(10 * 60);
/// Previews remembered at once (the oldest is forgotten first).
const PREVIEWS_KEPT: usize = 32;
/// A launch registers its process right after its pre-launch step; a clear that needs no agent
/// running also waits this long after the last launch (see `LaunchHold::idle`).
pub(crate) const LAUNCH_SETTLE: Duration = Duration::from_secs(30);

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

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// What a clear will remove, shown before it runs.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub(crate) struct ClearPlan {
    /// Names this preview when the clear is confirmed (set by [`Storage::plan`]).
    pub token: String,
    pub section: &'static str,
    pub row: String,
    /// The row's kind (`logs`, `worktree`, …): what an event says was cleared.
    pub kind: &'static str,
    pub action: &'static str,
    /// The paths that will be removed (local only: never in an event).
    pub paths: Vec<String>,
    /// What Git ignores in a worktree that no build makes again (a local `.env`): it goes too
    /// (local only: never in an event).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    /// How many there are: `ignored` names the first of them.
    #[serde(skip_serializing_if = "is_zero")]
    pub ignored_total: usize,
    /// The worktree's state the preview showed: a changed one needs a new preview.
    #[serde(skip)]
    pub state: Option<String>,
    /// What else the person should know first (`run_unfinished`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
    pub bytes: u64,
    pub files: u64,
}

/// What a clear removed, and what it couldn't.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Freed {
    pub bytes: u64,
    pub items: u64,
    pub failed: u64,
    /// Why items failed (local only: never in an event, which carries only the count).
    pub errors: Vec<String>,
}

impl Freed {
    pub(crate) fn removed(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.items += 1;
    }

    pub(crate) fn failed(&mut self, why: String) {
        self.failed += 1;
        self.errors.push(why);
    }

    /// An item that failed after part of it was removed.
    pub(crate) fn partly(&mut self, bytes: u64, why: String) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.failed(why);
    }
}

/// Who allowed a clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum By {
    /// The person, in Tamma Desktop, after the page showed what will go.
    Person,
    /// The autonomy policy, which automates the clear's action at the current dial.
    Policy,
}

impl By {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            By::Person => "person",
            By::Policy => "policy",
        }
    }

    /// The gate's decision as an act event names it.
    fn decision(self) -> act_events::Decision {
        match self {
            By::Person => act_events::Decision::Asked,
            By::Policy => act_events::Decision::Auto,
        }
    }
}

/// Who allowed a clear, and the clear action's effective autonomy level (`None` when the
/// policy could not be read).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Allowed {
    pub by: By,
    pub level: Option<u8>,
}

/// Records each item a clear acts on as [`act_events::STORAGE_CLEARED`]: what was done to which
/// path, what that freed, and the action and decision that allowed it.
pub(crate) struct ClearAct {
    store: tamma_store::Store,
    action: &'static str,
    allowed: Allowed,
    /// Set for a clear whose items are named by category only (build caches): its events
    /// carry the category instead of the path.
    category: Option<&'static str>,
}

impl ClearAct {
    pub(crate) fn new(store: tamma_store::Store, action: &'static str, allowed: Allowed) -> Self {
        ClearAct {
            store,
            action,
            allowed,
            category: None,
        }
    }

    /// The same recorder, naming each item by `category` and never by its path.
    pub(crate) fn pathless(&self, category: &'static str) -> ClearAct {
        ClearAct {
            store: self.store.clone(),
            action: self.action,
            allowed: self.allowed,
            category: Some(category),
        }
    }

    /// Records one item: `op` (`removed`, `emptied`, `truncated`) on `path`, shown relative to
    /// Tamma's folder `root` (else with the home folder as `~`), and what it freed. `done` is
    /// false when the item failed, wholly or part way.
    pub(crate) fn record_cleared(
        &self,
        op: &str,
        root: &Path,
        path: &Path,
        freed: Usage,
        done: bool,
    ) {
        let status = match (done, freed == Usage::default()) {
            (true, _) => "ok",
            (false, true) => "failed",
            (false, false) => "partial",
        };
        let mut payload = json!({
            "workflowId": null,
            "turnId": null,
            "toolCallId": null,
            "actionId": self.action,
            "level": self.allowed.level,
            "decision": self.allowed.by.decision().as_str(),
            "decidedBy": "tamma",
            "op": op,
            "bytes": freed.bytes,
            "files": freed.files,
            "status": status,
        });
        // A build cache is named by its category only: no path reaches the event store.
        match self.category {
            Some(category) => payload["category"] = json!(category),
            None => {
                payload["path"] =
                    json!(act_events::shown_path(&path.to_string_lossy(), Some(root)));
            }
        }
        let ty = EventType::parse(act_events::STORAGE_CLEARED).expect("an act event type parses");
        if let Err(e) = self
            .store
            .append(AppendRequest::events(vec![NewEvent::new(ty, payload)]))
        {
            tracing::warn!(error = %e, "failed to record a storage clear");
        }
    }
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
    /// The preview's token is unknown, expired or for another row: preview again.
    PreviewExpired(String),
    /// The worktree can't be read, so nobody can say what would go with it.
    Unreadable(String),
    /// The worktree holds unsaved work, which Tamma never clears.
    Unsaved(String),
    Failed(String),
}

impl ClearError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            ClearError::Unknown(_) => "STORAGE.UNKNOWN_TARGET",
            ClearError::NotClearable(_) => "STORAGE.NOT_CLEARABLE",
            ClearError::Active(_) => "STORAGE.ACTIVE",
            ClearError::PreviewExpired(_) => "STORAGE.PREVIEW_EXPIRED",
            ClearError::Unsaved(_) => "STORAGE.UNSAVED",
            ClearError::Unreadable(_) => "STORAGE.UNREADABLE",
            ClearError::Failed(_) => "STORAGE.CLEAR_FAILED",
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            ClearError::Unknown(m)
            | ClearError::NotClearable(m)
            | ClearError::Active(m)
            | ClearError::PreviewExpired(m)
            | ClearError::Unreadable(m)
            | ClearError::Unsaved(m)
            | ClearError::Failed(m) => m,
        }
    }
}

/// One part of what Tamma keeps.
pub(crate) trait Section: Send + Sync + std::fmt::Debug {
    fn id(&self) -> &'static str;

    /// Measures every row. Walks check `cancel` and stop early when it is set.
    fn measure(&self, cancel: &AtomicBool) -> Result<SectionReport, Cancelled>;

    /// How this section's expendable rows are cleared; `None` when everything in it is kept.
    fn clearing(&self) -> Option<&dyn Clearing> {
        None
    }
}

/// Clearing a section's expendable rows.
pub(crate) trait Clearing: Send + Sync {
    /// What clearing `row` would remove now.
    fn plan(&self, row: &str) -> Result<ClearPlan, ClearError>;

    /// Removes the items `plan` (this section's preview) listed. Each item is checked again and
    /// removed inside [`Gates::hold`], recorded through `act`, and the clear goes on past any
    /// that fail.
    fn clear(&self, plan: &ClearPlan, gates: &Gates, act: &ClearAct) -> Result<Freed, ClearError>;
}

/// What may go, read while [`Gates`] hold it still: no run can start, resume or finish, and no
/// agent can launch, until the item being cleared is gone.
#[derive(Debug)]
pub(crate) struct Held<'a> {
    pub runs: &'a EndedRuns,
    /// No provider or agent process runs, and none started within [`LAUNCH_SETTLE`].
    pub agents_idle: bool,
}

/// Runs a closure with a set read under a lock that keeps the set from changing.
pub(crate) type HoldFn = Arc<dyn Fn(&mut dyn FnMut(&EndedRuns)) + Send + Sync>;

/// The barriers each item of a clear is removed inside: the workflows database (no run
/// starts, resumes or finishes) and the launch hold (no agent starts).
#[derive(Clone)]
pub(crate) struct Gates {
    pub hold_runs: HoldFn,
    pub agents: tamma_core::agent_pids::AgentPidRegistry,
    pub launch_settle: Duration,
}

impl std::fmt::Debug for Gates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gates").finish_non_exhaustive()
    }
}

impl Default for Gates {
    /// Nothing finished; agents from a registry of its own.
    fn default() -> Self {
        Gates {
            hold_runs: Arc::new(|f| f(&EndedRuns::default())),
            agents: tamma_core::agent_pids::AgentPidRegistry::new(),
            launch_settle: LAUNCH_SETTLE,
        }
    }
}

impl Gates {
    /// Runs `f` (the check and removal of one item) with runs held and launches paused, so
    /// what `f` checks stays true until it returns. Held one item at a time, so the workflows
    /// service and agent launches wait only as long as one item takes.
    pub(crate) fn hold<T>(&self, f: impl FnOnce(&Held<'_>) -> T) -> T {
        let mut f = Some(f);
        let mut out = None;
        (self.hold_runs)(&mut |runs| {
            let launches = self.agents.hold_launches();
            out = f.take().map(|f| {
                f(&Held {
                    runs,
                    agents_idle: launches.idle(self.launch_settle),
                })
            });
        });
        out.expect("a hold runs its closure once")
    }

    /// Runs `f` with agent launches paused (not runs): for an item only agents could be using.
    /// `f` gets whether no agent runs and none started within the launch settle time.
    pub(crate) fn hold_launches<T>(&self, f: impl FnOnce(bool) -> T) -> T {
        let launches = self.agents.hold_launches();
        f(launches.idle(self.launch_settle))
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
    /// Free space on each disk Tamma's work lives on (roles and sizes, no path).
    pub disks: Vec<disk::Disk>,
    /// The size per category the Free space flow shows ([`disk::breakdown`]).
    pub breakdown: Value,
}

#[derive(Debug, Default)]
struct Cache {
    report: Option<(Report, Instant)>,
    /// The running measurement's cancel flag.
    running: Option<Arc<AtomicBool>>,
    /// Bumped by every refresh: a measurement only stores its report while it is current.
    generation: u64,
}

/// The registry of sections, the cached report and the open previews.
pub(crate) struct Storage {
    sections: Mutex<Vec<Arc<dyn Section>>>,
    /// The folders whose disks' free space is checked (none: no disk is checked).
    places: Option<disk::Places>,
    /// Below this much free space a disk is low ([`disk::LOW_FREE_BYTES`]).
    low_below: u64,
    cache: Mutex<Cache>,
    gates: Gates,
    previews: Mutex<HashMap<String, (ClearPlan, Instant)>>,
    /// How long a preview may be confirmed ([`PREVIEW_TTL`]).
    preview_ttl: Duration,
}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Storage")
            .field("sections", &self.sections)
            .field("places", &self.places.is_some())
            .field("low_below", &self.low_below)
            .finish_non_exhaustive()
    }
}

impl Default for Storage {
    fn default() -> Self {
        Storage {
            sections: Mutex::default(),
            places: None,
            low_below: disk::LOW_FREE_BYTES,
            cache: Mutex::default(),
            gates: Gates::default(),
            previews: Mutex::default(),
            preview_ttl: PREVIEW_TTL,
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Storage {
    /// The shipped sections over the daemon's own state root, store, workspace and workflows.
    pub(crate) fn for_state(state: &crate::ipc::router::ServerState) -> Arc<Self> {
        let workflows = state.workflows.clone();
        let agent_pids = state.agent_pids.clone();
        let w = workflows.clone();
        // Without the workflows database nothing is known to be finished: nothing a run owns
        // can be cleared.
        let gates = Gates {
            hold_runs: Arc::new(move |f| match &w {
                Some(w) => w.with_ended_runs(|runs| f(runs)),
                None => f(&EndedRuns::default()),
            }),
            agents: agent_pids.clone(),
            launch_settle: LAUNCH_SETTLE,
        };
        let loc = Locations {
            root: state.state_root.path().to_path_buf(),
            store: state.store.clone(),
            workspace: state.workspace.clone(),
            runs: Arc::new(move || {
                workflows
                    .as_ref()
                    .map(|w| w.ended_runs())
                    .unwrap_or_default()
            }),
            agents_busy: Arc::new(move || !agent_pids.snapshot().is_empty()),
            projects: project_folders(state.threads.clone()),
            package_caches: Arc::new(caches::package_caches_from_env),
        };
        let projects = loc.projects.clone();
        let root = loc.root.clone();
        let mut storage = Storage::with_gates(gates);
        storage.places = Some(Arc::new(move || disk::places(&root, &projects())));
        let storage = Arc::new(storage);
        for section in shipped_sections(&loc) {
            storage.register(section);
        }
        storage
    }

    /// No sections yet, clearing inside `gates`.
    pub(crate) fn with_gates(gates: Gates) -> Self {
        Storage {
            gates,
            ..Storage::default()
        }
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
        let mut report = Report {
            measured_at: tamma_core::now_rfc3339(),
            took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            total_bytes: out.iter().map(|s| s.bytes).fold(0, u64::saturating_add),
            sections: out,
            disks: self.disks(),
            breakdown: Value::Null,
        };
        report.breakdown = disk::breakdown(&report);
        Ok(report)
    }

    /// Free space on each disk now (cheap: one system call per disk, no walk).
    pub(crate) fn disks(&self) -> Vec<disk::Disk> {
        self.places
            .as_ref()
            .map(|places| disk::disks(&places(), self.low_below))
            .unwrap_or_default()
    }

    /// Checks these folders' disks, low below `low_below` bytes.
    #[cfg(test)]
    pub(crate) fn with_places(mut self, places: disk::Places, low_below: u64) -> Self {
        self.places = Some(places);
        self.low_below = low_below;
        self
    }

    /// The health finding for low free space on any disk, with the Free space action (the size
    /// per category comes from the last measurement). `None` when every disk has room.
    pub(crate) fn low_space_finding(&self) -> Option<crate::telemetry::Finding> {
        let disks = self.disks();
        let detail = disk::low_detail(&disks)?;
        let cache = lock(&self.cache);
        let report = cache.report.as_ref().map(|(r, _)| r);
        Some(crate::telemetry::Finding {
            code: disk::FINDING_CODE,
            detail,
            healable: false,
            action: Some(disk::free_space_action(&disks, report)),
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
            // Marks the measurement done however it ends, a panic included.
            let done = Finished {
                storage: this.clone(),
                generation,
            };
            if let Ok(report) = this.measure(&flag) {
                let mut cache = lock(&this.cache);
                if cache.generation == generation {
                    cache.report = Some((report, Instant::now()));
                }
            }
            drop(done);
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

    /// What clearing `section/row` would remove, remembered under its token so the clear can
    /// name it.
    pub(crate) fn plan(&self, section: &str, row: &str) -> Result<ClearPlan, ClearError> {
        let s = self
            .section(section)
            .ok_or_else(|| ClearError::Unknown(format!("no storage section `{section}`")))?;
        let mut plan = s
            .clearing()
            .ok_or_else(|| not_clearable(section, row))?
            .plan(row)?;
        plan.token = uuid::Uuid::new_v4().simple().to_string();
        let mut previews = lock(&self.previews);
        previews.retain(|_, (_, at)| at.elapsed() < self.preview_ttl);
        if previews.len() >= PREVIEWS_KEPT {
            let oldest = previews
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(token, _)| token.clone());
            previews.retain(|token, _| Some(token) != oldest.as_ref());
        }
        previews.insert(plan.token.clone(), (plan.clone(), Instant::now()));
        Ok(plan)
    }

    /// Clears what the preview `token` listed for `section/row`, records each item it acted on
    /// ([`act_events::STORAGE_CLEARED`]) and then the act-only [`CLEARED_EVENT`] summary, and
    /// starts a fresh measurement through `spawn`. The summary is recorded whenever the clear
    /// ran, failures included.
    pub(crate) fn clear_and_record(
        self: &Arc<Self>,
        store: &tamma_store::Store,
        section: &str,
        row: &str,
        token: &str,
        allowed: Allowed,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    ) -> Result<Value, ClearError> {
        let (plan, freed) = self.clear(section, row, token, store, allowed)?;
        crate::ipc::record_event(
            store,
            CLEARED_EVENT,
            cleared_payload(&plan, &freed, allowed.by.as_str()),
            &[],
        );
        self.start(true, spawn);
        if freed.items == 0 && freed.failed > 0 {
            return Err(ClearError::Failed(freed.errors.join("; ")));
        }
        Ok(json!({
            "action": plan.action,
            "section": plan.section,
            "row": plan.row,
            "category": plan.kind,
            "bytes_freed": freed.bytes,
            "items_removed": freed.items,
            "items_failed": freed.failed,
            "errors": freed.errors,
        }))
    }

    /// The action of the open preview `token` for `section/row`, without using it up (the
    /// caller checks it may run that action before clearing).
    pub(crate) fn previewed_action(
        &self,
        section: &str,
        row: &str,
        token: &str,
    ) -> Result<&'static str, ClearError> {
        match lock(&self.previews).get(token) {
            Some((plan, at))
                if at.elapsed() < self.preview_ttl
                    && plan.section == section
                    && plan.row == row =>
            {
                Ok(plan.action)
            }
            _ => Err(expired(section, row)),
        }
    }

    /// Clears what the preview `token` listed, inside the [`Gates`], recording each item in
    /// `store`. A token is used once.
    fn clear(
        &self,
        section: &str,
        row: &str,
        token: &str,
        store: &tamma_store::Store,
        allowed: Allowed,
    ) -> Result<(ClearPlan, Freed), ClearError> {
        let preview = {
            let mut previews = lock(&self.previews);
            let plan = match previews.get(token) {
                Some((plan, at))
                    if at.elapsed() < self.preview_ttl
                        && plan.section == section
                        && plan.row == row =>
                {
                    plan.clone()
                }
                _ => return Err(expired(section, row)),
            };
            previews.remove(token);
            plan
        };
        // The section may have been replaced since the preview (another store registering).
        let s = self.section(section);
        let clearing = s
            .as_deref()
            .and_then(|s| s.clearing())
            .ok_or_else(|| not_clearable(section, row))?;
        let act = ClearAct::new(store.clone(), preview.action, allowed);
        let freed = clearing.clear(&preview, &self.gates, &act)?;
        Ok((preview, freed))
    }
}

fn expired(section: &str, row: &str) -> ClearError {
    ClearError::PreviewExpired(format!(
        "no current preview for `{section}/{row}`; preview it again"
    ))
}

/// Tracked projects' folders, read from the threads service each time (none without it).
fn project_folders(threads: Option<Arc<tamma_threads::Threads>>) -> caches::ProjectFolders {
    Arc::new(move || {
        threads
            .as_ref()
            .and_then(|t| t.project_folders().ok())
            .unwrap_or_default()
            .into_iter()
            .map(|(_, _, path)| std::path::PathBuf::from(path))
            .collect()
    })
}

/// Marks a measurement done when dropped, unless a newer one replaced it.
struct Finished {
    storage: Arc<Storage>,
    generation: u64,
}

impl Drop for Finished {
    fn drop(&mut self) {
        let mut cache = lock(&self.storage.cache);
        if cache.generation == self.generation {
            cache.running = None;
        }
    }
}

/// The act-only payload of [`CLEARED_EVENT`]: the action, the section and row kind (also as
/// `category`, what a build cache's receipt names), and counts. Never a path, a reason or a file's contents.
fn cleared_payload(plan: &ClearPlan, freed: &Freed, by: &str) -> Value {
    json!({
        "action": plan.action,
        "section": plan.section,
        "kind": plan.kind,
        "category": plan.kind,
        "bytes_freed": freed.bytes,
        "items_removed": freed.items,
        "items_failed": freed.failed,
        "by": by,
    })
}

#[cfg(test)]
#[path = "storage/tests.rs"]
mod tests;
