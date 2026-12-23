//! A stage whose prompt the store is still downloading waits for it, with no limit, until it is
//! here or the person cancels the run. It never runs on another prompt and never fails for
//! it. While it waits, the chat of its project says why in one line; when it goes on, nothing
//! more is said.
//!
//! Every kind of run waits the same way: its drive stops where it is, the run keeps its status,
//! and the run's id is kept here with the store keys it waits for. Each time the store's
//! prompts change ([`Workflows::set_store_prompts`]) the runs whose prompts all came are driven
//! again. A run that was cancelled or ended waits for nothing. After a restart the recovery
//! drives the runs again, and they wait again if they must. When no prompt store answers on
//! this computer ([`Workflows::set_prompt_store_off`]), nothing waits: what is here answers.
//!
//! A start of a store flow whose definition may still come is kept in the database, when its
//! caller asks for that ([`Workflows::shared_flow_start`]), and made once when the flow comes
//! ([`Workflows::set_shared_flows`]). `workflow.cancel` with its id drops it. When no flow store
//! answers on this computer ([`Workflows::set_shared_flows_off`]), no flow may still come: no
//! start is kept, and those kept end.
//!
//! Kept starts have code floors, for safety only: at most [`MAX_HELD_STARTS_PER_PROJECT`] for a
//! project and [`MAX_HELD_START_BYTES`] each (a start past one is refused with its code, never
//! dropped). A kept start waits with no limit unless its flow's trigger says how long
//! (`held_start_max_age_secs`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::flow_store::LoadedPrompts;
use crate::orc::{ensure_orc, record_message, OrcMessage};
use crate::service::{lock, new_id, Workflows};

/// How the prompt store answered this computer, as the line in the chat says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PromptStoreLink {
    /// The prompts are coming.
    Downloading,
    /// The store cannot be reached: this computer may be offline.
    Offline,
    /// The store is reached and does not give the prompts (an error answer, a file that is not
    /// whole, a secure connection that fails).
    Failing,
    /// The store's index is one this version of Tamma cannot use (its format, its signature or
    /// its target): only an update gets the prompts.
    UpdateNeeded,
    /// A prompt came and could not be saved on this computer.
    CannotSave,
}

impl PromptStoreLink {
    /// The kind of the chat message, which Desktop shows in the person's language.
    pub fn kind(self) -> &'static str {
        match self {
            PromptStoreLink::Downloading => "prompts.downloading",
            PromptStoreLink::Offline => "prompts.offline",
            PromptStoreLink::Failing => "prompts.failing",
            PromptStoreLink::UpdateNeeded => "prompts.update_needed",
            PromptStoreLink::CannotSave => "prompts.cannot_save",
        }
    }

    /// The chat message's text, in English (Desktop shows its own words for `kind`).
    pub fn text(self) -> &'static str {
        match self {
            PromptStoreLink::Downloading => {
                "Getting Tamma's prompts, this takes a moment. Your request starts as soon as they're here."
            }
            PromptStoreLink::Offline => {
                "I can't download Tamma's prompts right now. If this computer is offline, connect it to the internet. I'll go on by myself when they arrive."
            }
            PromptStoreLink::Failing => {
                "Tamma's prompt store isn't answering right now. I'll keep trying, and your request starts as soon as the prompts are here."
            }
            PromptStoreLink::UpdateNeeded => {
                "Tamma needs an update to get its prompts. Please install it; your request starts as soon as the prompts are here."
            }
            PromptStoreLink::CannotSave => {
                "Tamma can't save prompts on this computer; check free disk space. Your request starts as soon as they're saved."
            }
        }
    }
}

/// Called when a run starts to wait, so the host checks the store now.
pub type PromptWaitHook = Arc<dyn Fn() + Send + Sync>;

/// Whether the daemon is stopping: kept starts are made no more once it is.
pub type KeptStartsStopping = Arc<dyn Fn() -> bool + Send + Sync>;

/// Whether who asked for a kept start (its principal) may still have it made.
pub type PrincipalCheck = Arc<dyn Fn(&str) -> Asker + Send + Sync>;

/// What is known now about who asked for a kept start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asker {
    /// It may have the start made.
    May,
    /// It may no longer (a paired device since revoked): the start ends without a run.
    MayNot,
    /// It cannot be told yet (remote access still opening, or the device's record could not be
    /// read): the start stays kept, and is made when it can be told
    /// ([`Workflows::make_kept_starts`]).
    NotKnownYet,
}

/// Called with a point and an id as a kept flow start reaches it (tests only).
#[cfg(feature = "test-fixtures")]
pub type HeldStartHook = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// What a kept store flow start's id starts with: `workflow.cancel` takes it.
pub const HELD_PREFIX: &str = "held-";

/// `workflow.cancel` of a kept start that already started: its `workflow_id` is the run.
pub const HELD_START_STARTED: &str = "WORKFLOW.HELD_START.STARTED";

/// `workflow.cancel` of a kept start that is no longer kept (cancelled, or it ended without a
/// run).
pub const HELD_START_GONE: &str = "WORKFLOW.HELD_START.GONE";

/// A start that cannot be kept: its project has [`MAX_HELD_STARTS_PER_PROJECT`] kept already.
pub const HELD_START_TOO_MANY: &str = "WORKFLOW.HELD_START.TOO_MANY";

/// A start that cannot be kept: it is larger than [`MAX_HELD_START_BYTES`].
pub const HELD_START_TOO_LARGE: &str = "WORKFLOW.HELD_START.TOO_LARGE";

/// A start was kept until its flow comes (ids only).
pub const HELD_START_KEPT_EVENT: &str = "WORKFLOW.HELD_START.KEPT";

/// A kept start was cancelled; it never runs (ids only).
pub const HELD_START_CANCELLED_EVENT: &str = "WORKFLOW.HELD_START.CANCELLED";

/// The most starts kept at once for one project.
pub const MAX_HELD_STARTS_PER_PROJECT: u32 = 64;

/// The most bytes one kept start stores: its input and the rest of what was asked.
pub const MAX_HELD_START_BYTES: usize = 64 * 1024;

/// Whether `id` names a kept store flow start.
pub fn is_held_id(id: &str) -> bool {
    id.starts_with(HELD_PREFIX)
}

/// A run that waits for prompts.
#[derive(Debug, Clone)]
struct Wait {
    project_id: String,
    keys: BTreeSet<String>,
}

/// What waits for the prompt store, in this process.
#[derive(Default)]
pub(crate) struct PromptWaits {
    runs: Mutex<BTreeMap<String, Wait>>,
    /// How the store answered last; `None` before it answered.
    link: Mutex<Option<PromptStoreLink>>,
    /// The lines said to projects with a run waiting now, one per project and state; a
    /// project's are forgotten when its last waiting run goes on or is let go, so a later wait
    /// is told again.
    said: Mutex<BTreeSet<(String, PromptStoreLink)>>,
    hook: Mutex<Option<PromptWaitHook>>,
    /// Taken by each kept flow start as it is made and by its cancel, so a start cancelled
    /// once its row was read never runs, and a cancel after it ran says so.
    held_starts: Mutex<()>,
    /// Whether a kept start's principal may still have it made; none: every one may.
    principal_check: Mutex<Option<PrincipalCheck>>,
    /// Whether the host provided the flows once ([`Workflows::set_shared_flows`]). Until then
    /// no flow is known as missing, so [`Workflows::make_kept_starts`] makes nothing; the
    /// first flows make the kept starts themselves.
    flows_provided: std::sync::atomic::AtomicBool,
    /// Whether the last pass over the kept starts left one whose asker could not be told yet.
    asker_not_known: std::sync::atomic::AtomicBool,
    /// Whether the daemon is stopping; none: it never is.
    stopping: Mutex<Option<KeptStartsStopping>>,
    /// Called at named points of a kept start (`before_hold`, `before_start`), for tests that
    /// change things in between.
    #[cfg(feature = "test-fixtures")]
    held_hook: Mutex<Option<HeldStartHook>>,
}

/// What a kept flow start that ended without a run says in its project's chat. One whose
/// project is gone says nothing, however it ended: there is no chat of it to say it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldStartEnd {
    /// The store does not offer the flow.
    Unavailable,
    /// The flow's definition came and did not load in this version of Tamma.
    Off,
    /// The flow that came does not take this start (its trigger, or how it runs).
    Invalid,
    /// A run a moment ago already did it; its result stands.
    Recent,
    /// It waited longer than its flow's trigger lets a start wait.
    Expired,
    /// Who asked for it (a paired device since revoked) may no longer.
    NotAllowed,
    /// It could not start.
    Failed,
}

impl HeldStartEnd {
    /// What a start's answer or error says about how it ended, when no run came of it.
    fn of(answer: &Result<Value>) -> Option<HeldStartEnd> {
        match answer {
            Ok(a) if a["skipped"] == true => Some(match a["reason"].as_str() {
                Some("recent") => HeldStartEnd::Recent,
                _ => HeldStartEnd::Unavailable,
            }),
            Ok(_) => None,
            Err(e) if e.stable_code() == Some(crate::shared_flows::FLOW_DISABLED) => {
                Some(HeldStartEnd::Off)
            }
            Err(e) if e.code == tamma_core::ErrorCode::InvalidParams => Some(HeldStartEnd::Invalid),
            Err(_) => Some(HeldStartEnd::Failed),
        }
    }

    /// The chat message's kind, which Desktop shows in the person's language.
    pub fn kind(self) -> &'static str {
        match self {
            HeldStartEnd::Unavailable => "flows.held_unavailable",
            HeldStartEnd::Off => "flows.held_off",
            HeldStartEnd::Invalid => "flows.held_invalid",
            HeldStartEnd::Recent => "flows.held_recent",
            HeldStartEnd::Expired => "flows.held_expired",
            HeldStartEnd::NotAllowed => "flows.held_not_allowed",
            HeldStartEnd::Failed => "flows.held_failed",
        }
    }

    /// The chat message's text, in English.
    pub fn text(self) -> &'static str {
        match self {
            HeldStartEnd::Unavailable => {
                "A request that waited for Tamma's flows didn't start: the flow store no longer offers what it needs."
            }
            HeldStartEnd::Off => {
                "A request that waited for Tamma's flows didn't start: the definition of the flow it needs came, and this version of Tamma can't use it."
            }
            HeldStartEnd::Invalid => {
                "A request that waited for Tamma's flows didn't start: the flow that came doesn't take this kind of request."
            }
            HeldStartEnd::Recent => {
                "A request that waited for Tamma's flows didn't run again: it ran a moment ago, and that result stands."
            }
            HeldStartEnd::Expired => {
                "A request that waited for Tamma's flows didn't start: it waited too long. Ask for it again if you still need it."
            }
            HeldStartEnd::NotAllowed => {
                "A request that waited for Tamma's flows didn't start: the device that asked for it is no longer allowed."
            }
            HeldStartEnd::Failed => {
                "A request that waited for Tamma's flows couldn't start. Please ask for it again."
            }
        }
    }
}

/// A kept store flow start, as its row has it.
struct Held {
    flow: String,
    project: String,
    trigger: String,
    raw: Value,
    principal: String,
    held_at: String,
}

/// The store keys a `PROMPT.DOWNLOADING` error waits for.
pub(crate) fn keys_of(e: &WorkflowError) -> BTreeSet<String> {
    e.data
        .as_ref()
        .and_then(|d| d["keys"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// Whether nothing more of `keys` will come with `loaded`: each is here or no longer listed,
/// or no store answers at all. What answers now is what answers.
fn arrived(loaded: &LoadedPrompts, keys: &BTreeSet<String>) -> bool {
    loaded.store_off
        || (loaded.seq.is_some() && keys.iter().all(|k| !loaded.downloading.contains(k)))
}

/// Whether the store may still bring flow `id`, which is not here now: a store answers on this
/// computer, and its index has not come yet, or lists it and its file is still downloading.
pub(crate) fn still_coming(flows: &crate::shared_flows::Loaded, id: &str) -> bool {
    !flows.store_off
        && flows.flow(id).is_none()
        && flows.broken(id).is_none()
        && matches!(
            flows.absent(id),
            crate::shared_flows::DOWNLOADING | crate::shared_flows::NOT_FETCHED
        )
}

/// Whether `e` says a stage waits for prompts still downloading.
pub(crate) fn is_downloading(e: &WorkflowError) -> bool {
    e.stable_code() == Some(crate::ports::PROMPTS_DOWNLOADING)
}

impl Workflows {
    /// Installs what is told when a run starts to wait for prompts.
    pub fn on_prompt_wait(&self, hook: PromptWaitHook) {
        *lock(&self.prompt_waits.hook) = Some(hook);
    }

    /// Says that no prompt store answers on this computer: what is here is all there will be,
    /// so no stage waits, and the runs waiting now go on with what answers.
    pub fn set_prompt_store_off(&self) {
        let mut loaded = (*self.store_prompts()).clone();
        loaded.store_off = true;
        self.set_store_prompts(loaded);
    }

    /// Says that no flow store answers on this computer: no flow that is not here may still
    /// come, so no start is kept, and the starts kept now end.
    pub fn set_shared_flows_off(&self) {
        let mut flows = (*self.shared_flows()).clone();
        flows.store_off = true;
        self.set_shared_flows(flows);
    }

    /// Installs what says whether a kept start's principal may still have it made, asked as
    /// each one is made: a paired device revoked meanwhile may not.
    pub fn set_principal_check(&self, check: PrincipalCheck) {
        *lock(&self.prompt_waits.principal_check) = Some(check);
    }

    /// The store keys waiting runs need, to be fetched before the others.
    pub fn wanted_prompts(&self) -> BTreeSet<String> {
        self.live_waits()
            .into_values()
            .flat_map(|w| w.keys)
            .collect()
    }

    /// Whether any run still waits for prompts.
    pub fn waits_for_prompts(&self) -> bool {
        !self.live_waits().is_empty()
    }

    /// How the prompt store answered last, if it did.
    pub fn prompt_store_link(&self) -> Option<PromptStoreLink> {
        *lock(&self.prompt_waits.link)
    }

    /// Says how the prompt store answered now. Each project with a run waiting is told, once
    /// per state while this process runs.
    pub fn set_prompt_store_link(&self, link: PromptStoreLink) {
        *lock(&self.prompt_waits.link) = Some(link);
        let projects: BTreeSet<String> = self
            .live_waits()
            .into_values()
            .map(|w| w.project_id)
            .collect();
        for project in projects {
            self.say_prompt_line(&project, link);
        }
    }

    /// Parks run `run_id` of `project_id` until the prompts `e` waits for are here, and asks
    /// the host to check the store now; its answer is what the chat says. The run's drive
    /// stops; nothing about the run is changed.
    pub(crate) fn wait_for_prompts(&self, run_id: &str, project_id: &str, e: &WorkflowError) {
        let keys = keys_of(e);
        let (new, came) = {
            let mut runs = lock(&self.prompt_waits.runs);
            let wait = Wait {
                project_id: project_id.to_owned(),
                keys: keys.clone(),
            };
            let new = runs.insert(run_id.to_owned(), wait).is_none();
            // A change published between the stage's lookup and this insert is seen here: its
            // release took this lock after the new prompts were set.
            let came = arrived(&self.store_prompts(), &keys);
            if came {
                runs.remove(run_id);
            }
            (new, came)
        };
        if came {
            self.forget_said(BTreeSet::from([project_id.to_owned()]));
            self.kick(run_id);
            return;
        }
        if new {
            tracing::info!(run_id, keys = ?keys, "a stage waits for prompts still downloading");
            let hook = lock(&self.prompt_waits.hook).clone();
            if let Some(hook) = hook {
                hook();
            }
        }
    }

    /// Run `run_id` waits for no prompt any more (it was cancelled).
    pub(crate) fn forget_prompt_wait(&self, run_id: &str) {
        let gone = lock(&self.prompt_waits.runs).remove(run_id);
        self.forget_said(gone.into_iter().map(|w| w.project_id).collect());
    }

    /// Forgets the lines said to each of `projects` that has no run waiting any more.
    fn forget_said(&self, projects: BTreeSet<String>) {
        if projects.is_empty() {
            return;
        }
        let waiting: BTreeSet<String> = lock(&self.prompt_waits.runs)
            .values()
            .map(|w| w.project_id.clone())
            .collect();
        lock(&self.prompt_waits.said)
            .retain(|(project, _)| waiting.contains(project) || !projects.contains(project));
    }

    /// Drives again each run whose prompts all came with `loaded` (a run that ended meanwhile
    /// does nothing when driven).
    pub(crate) fn release_prompt_waits(&self, loaded: &LoadedPrompts) {
        let ready: Vec<(String, Wait)> = {
            let mut runs = lock(&self.prompt_waits.runs);
            let ready: Vec<String> = runs
                .iter()
                .filter(|(_, w)| arrived(loaded, &w.keys))
                .map(|(id, _)| id.clone())
                .collect();
            ready
                .into_iter()
                .filter_map(|id| runs.remove(&id).map(|w| (id, w)))
                .collect()
        };
        self.forget_said(ready.iter().map(|(_, w)| w.project_id.clone()).collect());
        for (id, _) in ready {
            tracing::info!(run_id = %id, "the prompts a stage waited for are here");
            self.kick(&id);
        }
    }

    /// The waits of runs still going; those of runs read as cancelled or ended are dropped (a
    /// run that could not be read keeps its wait).
    fn live_waits(&self) -> BTreeMap<String, Wait> {
        let mut waits = lock(&self.prompt_waits.runs).clone();
        let ended: Vec<String> = waits
            .keys()
            .filter(|id| matches!(self.run_is_live(id), Ok(false)))
            .cloned()
            .collect();
        if !ended.is_empty() {
            let mut projects = BTreeSet::new();
            let mut runs = lock(&self.prompt_waits.runs);
            for id in &ended {
                runs.remove(id);
                if let Some(w) = waits.remove(id) {
                    projects.insert(w.project_id);
                }
            }
            drop(runs);
            self.forget_said(projects);
        }
        waits
    }

    /// Says `link`'s line in `project_id`'s chat, once per project and state while a run of it
    /// waits. A line that could not be written is tried again at the next answer.
    fn say_prompt_line(&self, project_id: &str, link: PromptStoreLink) {
        let mut said = lock(&self.prompt_waits.said);
        let entry = (project_id.to_owned(), link);
        if said.contains(&entry) {
            return;
        }
        match self.say_line(project_id, link.kind(), link.text()) {
            Ok(()) => {
                said.insert(entry);
            }
            Err(e) => {
                let code = e.stable_code().unwrap_or("internal");
                tracing::warn!(code, "why a stage waits for prompts was not said");
            }
        }
    }

    /// Says `text` (of `kind`) in `project_id`'s chat, from the Orchestrator.
    fn say_line(&self, project_id: &str, kind: &str, text: &str) -> Result<()> {
        let now = self.now();
        self.tx(|tx| say_line_in(tx, project_id, kind, text, &now))
    }

    /// Keeps a store flow start whose flow may still come, to make it when the flow is here.
    /// A start whose caller (`principal`) gives the same `command_id` for the same flow, project
    /// and trigger as one it has kept already is that one (another caller's never is); a start without one is kept on its own, whatever its
    /// input. Its id. Refused past the floors: [`HELD_START_TOO_MANY`], [`HELD_START_TOO_LARGE`].
    pub(crate) fn hold_shared_flow_start(&self, raw: &Value, principal: &str) -> Result<String> {
        let field = |k: &str| raw[k].as_str().unwrap_or_default().to_owned();
        let (flow, project, trigger) = (field("flow_id"), field("project_id"), field("trigger"));
        let request: Option<String> = raw["command_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let now = self.now();
        self.held_hook("before_hold", &flow);
        self.tx(|tx| {
            if let Some(request) = &request {
                let kept: Option<String> = tx
                    .query_row(
                        "SELECT held_id FROM held_flow_starts
                         WHERE flow_id = ?1 AND project_id = ?2 AND trigger = ?3
                           AND principal = ?4 AND request_id = ?5",
                        params![flow, project, trigger, principal, request],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(id) = kept {
                    return Ok(id);
                }
            }
            let held: i64 = tx.query_row(
                "SELECT COUNT(*) FROM held_flow_starts WHERE project_id = ?1",
                [&project],
                |r| r.get(0),
            )?;
            if held >= i64::from(MAX_HELD_STARTS_PER_PROJECT) {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::Conflict,
                    HELD_START_TOO_MANY,
                    format!(
                        "This project already has {MAX_HELD_STARTS_PER_PROJECT} requests waiting \
                         for Tamma's flows; cancel one, or wait for the flows to arrive."
                    ),
                )
                .with_data(json!({"code": HELD_START_TOO_MANY,
                    "max": MAX_HELD_STARTS_PER_PROJECT})));
            }
            let id = format!("{HELD_PREFIX}{}", new_id());
            let mut start = raw.clone();
            // Made in the background when its flow comes: nobody waits on that call. Its id is
            // the start's command id, so a start made again after a restart is the same run.
            start["wait"] = json!(false);
            start["command_id"] = json!(id);
            let stored = start.to_string();
            if stored.len() > MAX_HELD_START_BYTES {
                return Err(WorkflowError::coded(
                    tamma_core::ErrorCode::InvalidParams,
                    HELD_START_TOO_LARGE,
                    format!(
                        "This request is too large to keep while its flow downloads (at most \
                         {MAX_HELD_START_BYTES} bytes)."
                    ),
                )
                .with_data(json!({"code": HELD_START_TOO_LARGE, "max": MAX_HELD_START_BYTES})));
            }
            tx.execute(
                "INSERT INTO held_flow_starts
                   (held_id, flow_id, project_id, trigger, request_id, raw, principal, held_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![id, flow, project, trigger, request, stored, principal, now],
            )?;
            ev(
                HELD_START_KEPT_EVENT,
                json!({"heldId": id, "flowId": flow, "projectId": project, "trigger": trigger}),
            )
            .tag("projectId", &project)
            .emit(tx)?;
            Ok(id)
        })
    }

    /// Makes each kept store flow start whose flow no longer may come: it starts, or its
    /// project's chat says why it did not. Each is made once; one cancelled meanwhile never.
    pub(crate) fn start_held_shared_flows(&self) {
        let ids = self.read(|c| {
            let mut stmt =
                c.prepare("SELECT held_id FROM held_flow_starts ORDER BY held_at, rowid")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        let ids = match ids {
            Ok(ids) => ids,
            Err(e) => {
                let code = e.stable_code().unwrap_or("internal");
                tracing::warn!(code, "kept flow starts were not read");
                return;
            }
        };
        self.prompt_waits
            .asker_not_known
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let stopping = lock(&self.prompt_waits.stopping).clone();
        for id in ids {
            // The daemon is stopping: the rest stay kept, to be made after the restart.
            if stopping.as_ref().is_some_and(|stopping| stopping()) {
                tracing::info!("the daemon is stopping; the other kept flow starts stay kept");
                break;
            }
            self.held_hook("before_start", &id);
            if let Err(e) = self.start_held(&id) {
                let code = e.stable_code().unwrap_or("internal");
                tracing::warn!(code, "a kept flow start was not made");
            }
        }
    }

    /// Makes kept start `id` if it is still kept and its flow no longer may come: unless its
    /// project is gone (it is let go, saying nothing), it waited longer than its flow's trigger
    /// allows (no value: no limit), or who asked may no longer. One whose asker cannot be told
    /// yet stays kept. It is let go in the transaction that says how it ended, so a line that
    /// could not be written leaves it kept, to end again.
    fn start_held(&self, id: &str) -> Result<()> {
        let _one = lock(&self.prompt_waits.held_starts);
        // Cancelled once the list was read.
        let Some(held) = self.read_held(id)? else {
            return Ok(());
        };
        let Held {
            flow,
            project,
            trigger,
            raw,
            principal,
            held_at,
        } = held;
        // Made before a restart that came ahead of letting it go: its run stands, nothing more
        // is made or said (made now, a flow off since would read as a failure).
        if self.held_start_run(id)?.is_some() {
            return self.end_held(id, &project, None);
        }
        let flows = self.shared_flows();
        if still_coming(&flows, &flow) {
            return Ok(());
        }
        // Its project is gone: there is no chat of it to say how it ended in. (The host's registry
        // answers `None` only for a project it does not have: every project it has has a folder,
        // `projects.path` being `NOT NULL` in tamma-threads' `db.rs`.)
        if self.hygiene_folder(&project)?.is_none() {
            tracing::info!(flow = %flow, "a kept flow start's project is gone");
            return self.end_held(id, &project, None);
        }
        let asker = self.asker(&principal);
        if asker == Asker::NotKnownYet {
            tracing::info!(flow = %flow, "who asked for a kept flow start cannot be told yet");
            self.prompt_waits
                .asker_not_known
                .store(true, std::sync::atomic::Ordering::SeqCst);
            return Ok(());
        }
        let max_age = flows
            .startable(&flow)
            .and_then(|f| f.triggers.get(&trigger))
            .and_then(|rule| rule.held_start_max_age_secs);
        let end = if max_age
            .is_some_and(|max| i128::from(self.secs_since(&held_at)) > i128::from(max))
        {
            tracing::info!(flow = %flow, ?max_age, "a kept flow start waited too long");
            Some(HeldStartEnd::Expired)
        } else if asker == Asker::MayNot {
            tracing::info!(flow = %flow, "who asked for a kept flow start may no longer");
            Some(HeldStartEnd::NotAllowed)
        } else {
            let answer = self
                .cfg
                .faults
                .hit("flows.held_start")
                .and_then(|()| self.shared_flow_run_holding(&flows, raw, &principal, false));
            match &answer {
                // Its project went since it was looked for: there is no chat of it to say this in.
                Ok(a) if a["skipped"] == true && a["reason"] == "no_project" => {
                    tracing::info!(flow = %flow, "a kept flow start's project is gone");
                    None
                }
                Ok(a) => {
                    if a["skipped"] == true {
                        tracing::info!(flow = %flow, reason = %a["reason"], "a kept flow start did not start");
                    }
                    HeldStartEnd::of(&answer)
                }
                Err(e) => {
                    // Its code only: a failed start's message may carry what a tool answered.
                    let code = e.stable_code().unwrap_or("internal");
                    tracing::warn!(flow = %flow, code, "a kept flow start failed");
                    HeldStartEnd::of(&answer)
                }
            }
        };
        self.end_held(id, &project, end)
    }

    /// Kept start `id`'s row, if it is still kept.
    fn read_held(&self, id: &str) -> Result<Option<Held>> {
        self.read(|c| {
            let row = c
                .query_row(
                    "SELECT flow_id, project_id, trigger, raw, principal, held_at
                     FROM held_flow_starts WHERE held_id = ?1",
                    [id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                        ))
                    },
                )
                .optional()?;
            row.map(|(flow, project, trigger, raw, principal, held_at)| {
                Ok::<_, WorkflowError>(Held {
                    flow,
                    project,
                    trigger,
                    raw: serde_json::from_str(&raw)?,
                    principal,
                    held_at,
                })
            })
            .transpose()
        })
    }

    /// The run kept start `id` made, by its start's receipt, if it made one.
    fn held_start_run(&self, id: &str) -> Result<Option<Value>> {
        let response: Option<String> = self.read(|c| {
            Ok(c.query_row(
                "SELECT response FROM receipts WHERE scope = 'workflow.start' AND command_id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
        })?;
        response
            .map(|r| serde_json::from_str::<Value>(&r).map_err(WorkflowError::from))
            .transpose()
    }

    /// Lets kept start `id` go and says `end`'s line in `project_id`'s chat, in one
    /// transaction.
    fn end_held(&self, id: &str, project_id: &str, end: Option<HeldStartEnd>) -> Result<()> {
        let now = self.now();
        self.tx(|tx| {
            tx.execute("DELETE FROM held_flow_starts WHERE held_id = ?1", [id])?;
            if let Some(end) = end {
                say_line_in(tx, project_id, end.kind(), end.text(), &now)?;
            }
            Ok(())
        })
    }

    /// What is known now about `principal`, who asked for a kept start; with no check
    /// installed, every one may.
    fn asker(&self, principal: &str) -> Asker {
        let check = lock(&self.prompt_waits.principal_check).clone();
        check.map_or(Asker::May, |check| check(principal))
    }

    /// Makes each kept start whose flow is here, as when the flows change: the host calls it
    /// when who asked for one can be told now (remote access opened). Nothing before the host
    /// provided the flows once: with none yet, every flow would read as not offered, and the
    /// first flows make the kept starts themselves.
    pub fn make_kept_starts(&self) {
        if self
            .prompt_waits
            .flows_provided
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            self.start_held_shared_flows();
        }
    }

    /// Whether the last pass over the kept starts left one kept because who asked for it could
    /// not be told yet (a paired device's record unreadable): the host asks again soon.
    pub fn kept_start_waits_on_its_asker(&self) -> bool {
        self.prompt_waits
            .asker_not_known
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Installs what says the daemon is stopping: from then on, a pass over the kept starts
    /// makes no more of them (they stay kept, and are made after the restart).
    pub fn set_kept_starts_stopping(&self, stopping: KeptStartsStopping) {
        *lock(&self.prompt_waits.stopping) = Some(stopping);
    }

    /// Records that the host provided the flows, once they are in place.
    pub(crate) fn flows_were_provided(&self) {
        self.prompt_waits
            .flows_provided
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The ids of the starts of `flow_id` kept for `project_id`, oldest first.
    pub(crate) fn held_starts_of(&self, flow_id: &str, project_id: &str) -> Result<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT held_id FROM held_flow_starts WHERE flow_id = ?1 AND project_id = ?2
                 ORDER BY held_at, rowid",
            )?;
            let rows = stmt.query_map([flow_id, project_id], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    #[cfg(feature = "test-fixtures")]
    fn held_hook(&self, point: &str, id: &str) {
        let hook = lock(&self.prompt_waits.held_hook).clone();
        if let Some(hook) = hook {
            hook(point, id);
        }
    }

    #[cfg(not(feature = "test-fixtures"))]
    fn held_hook(&self, _point: &str, _id: &str) {}

    /// Calls `hook` with the point and the flow (`before_hold`) or kept start (`before_start`)
    /// as a kept flow start reaches it.
    #[cfg(feature = "test-fixtures")]
    pub fn on_held_start_for_tests(&self, hook: HeldStartHook) {
        *lock(&self.prompt_waits.held_hook) = Some(hook);
    }

    /// `workflow.cancel` of a kept store flow start: it never starts.
    /// One that was made already is not cancelled: the answer says it started, and the run it
    /// started, which a cancel of its own stops.
    pub(crate) fn cancel_held_start(&self, id: &str) -> Result<Value> {
        let _one = lock(&self.prompt_waits.held_starts);
        let dropped = self.tx(|tx| {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT flow_id, project_id FROM held_flow_starts WHERE held_id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((flow, project)) = row else {
                return Ok(false);
            };
            tx.execute("DELETE FROM held_flow_starts WHERE held_id = ?1", [id])?;
            ev(
                HELD_START_CANCELLED_EVENT,
                json!({"heldId": id, "flowId": flow, "projectId": project}),
            )
            .tag("projectId", &project)
            .emit(tx)?;
            Ok(true)
        })?;
        if dropped {
            return Ok(json!({"workflow_id": id, "status": "cancelled", "tasks_cancelled": 0}));
        }
        match self.held_start_run(id)? {
            Some(run) => Err(WorkflowError::coded(
                tamma_core::ErrorCode::Conflict,
                HELD_START_STARTED,
                "This request already started when its flow arrived; cancel its run instead.",
            )
            .with_data(json!({"code": HELD_START_STARTED, "workflow_id": run["workflow_id"]}))),
            None => Err(WorkflowError::coded(
                tamma_core::ErrorCode::NotFound,
                HELD_START_GONE,
                format!("no kept flow start {id}"),
            )),
        }
    }
}

/// Says `text` (of `kind`) in `project_id`'s chat, from the Orchestrator, in `conn`'s
/// transaction.
fn say_line_in(
    conn: &rusqlite::Connection,
    project_id: &str,
    kind: &str,
    text: &str,
    now: &str,
) -> Result<()> {
    let orc_id = ensure_orc(conn, project_id, now)?;
    let id = record_message(
        conn,
        &OrcMessage {
            channel: "chat",
            direction: "outbound",
            project_id,
            kind,
            body: json!({"text": text}),
            correlation_id: None,
            causation_id: None,
        },
        now,
    )?;
    ev(
        "ORC.MESSAGE.APPENDED",
        json!({"projectId": project_id, "text": text, "author": "orc", "messageId": id,
            "kind": kind}),
    )
    .tag("projectId", project_id)
    .tag("orcId", &orc_id)
    .emit(conn)
}
