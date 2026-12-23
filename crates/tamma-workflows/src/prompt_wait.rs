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
//! ([`Workflows::set_shared_flows`]). `workflow.cancel` with its id drops it.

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

/// What a kept store flow start's id starts with: `workflow.cancel` takes it.
pub const HELD_PREFIX: &str = "held-";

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
    /// The lines said, one per project and state while this process runs.
    said: Mutex<BTreeSet<(String, PromptStoreLink)>>,
    hook: Mutex<Option<PromptWaitHook>>,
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

/// Whether the store may still bring flow `id`, which is not here now: its index has not come
/// yet, or lists it and its file is still downloading.
pub(crate) fn still_coming(flows: &crate::shared_flows::Loaded, id: &str) -> bool {
    flows.flow(id).is_none()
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
        lock(&self.prompt_waits.runs).remove(run_id);
    }

    /// Drives again each run whose prompts all came with `loaded`; one that ended meanwhile is
    /// only let go.
    pub(crate) fn release_prompt_waits(&self, loaded: &LoadedPrompts) {
        let ready: Vec<String> = {
            let mut runs = lock(&self.prompt_waits.runs);
            let ready: Vec<String> = runs
                .iter()
                .filter(|(_, w)| arrived(loaded, &w.keys))
                .map(|(id, _)| id.clone())
                .collect();
            for id in &ready {
                runs.remove(id);
            }
            ready
        };
        for id in ready {
            if self.run_is_live(&id) {
                tracing::info!(run_id = %id, "the prompts a stage waited for are here");
                self.kick(&id);
            }
        }
    }

    /// The waits of runs still going; those of runs cancelled or ended are dropped.
    fn live_waits(&self) -> BTreeMap<String, Wait> {
        let mut waits = lock(&self.prompt_waits.runs).clone();
        let ended: Vec<String> = waits
            .keys()
            .filter(|id| !self.run_is_live(id))
            .cloned()
            .collect();
        if !ended.is_empty() {
            let mut runs = lock(&self.prompt_waits.runs);
            for id in &ended {
                runs.remove(id);
                waits.remove(id);
            }
        }
        waits
    }

    /// Whether run `id`, of whichever engine, has not ended.
    fn run_is_live(&self, id: &str) -> bool {
        let status = self.read(|c| {
            if id.starts_with(crate::requirements::driver::RUN_PREFIX) {
                Ok(crate::requirements::store::load(c, id)?.status)
            } else if crate::devruns::is_run_id(id) {
                Ok(crate::devruns::store::load(c, id)?.status)
            } else {
                Ok(crate::engine::load_workflow(c, id)?.status)
            }
        });
        status.is_ok_and(|s| {
            s == crate::requirements::store::status::ACTIVE
                || matches!(s.as_str(), "running" | "waiting" | "escalated")
        })
    }

    /// Says `link`'s line in `project_id`'s chat, once per project and state.
    fn say_prompt_line(&self, project_id: &str, link: PromptStoreLink) {
        if project_id.is_empty() {
            return;
        }
        let first = lock(&self.prompt_waits.said).insert((project_id.to_owned(), link));
        if !first {
            return;
        }
        let (kind, text, now) = (link.kind(), link.text(), self.now());
        let said = self.tx(|tx| {
            let orc_id = ensure_orc(tx, project_id, &now)?;
            let id = record_message(
                tx,
                &OrcMessage {
                    channel: "chat",
                    direction: "outbound",
                    project_id,
                    kind,
                    body: json!({"text": text}),
                    correlation_id: None,
                    causation_id: None,
                },
                &now,
            )?;
            ev(
                "ORC.MESSAGE.APPENDED",
                json!({"projectId": project_id, "text": text, "author": "orc", "messageId": id,
                    "kind": kind}),
            )
            .tag("projectId", project_id)
            .tag("orcId", &orc_id)
            .emit(tx)
        });
        if let Err(e) = said {
            tracing::warn!(error = %e, "why a stage waits for prompts was not said");
        }
    }

    /// Keeps a store flow start whose flow may still come, to make it when the flow is here.
    /// A start with the same flow, project, trigger and input as one kept already is that one.
    /// Its id.
    pub(crate) fn hold_shared_flow_start(&self, raw: &Value, principal: &str) -> Result<String> {
        let field = |k: &str| raw[k].as_str().unwrap_or_default().to_owned();
        let (flow, project, trigger) = (field("flow_id"), field("project_id"), field("trigger"));
        let input = raw["input"].to_string();
        let now = self.now();
        self.tx(|tx| {
            let kept: Option<String> = tx
                .query_row(
                    "SELECT held_id FROM held_flow_starts
                     WHERE flow_id = ?1 AND project_id = ?2 AND trigger = ?3 AND input = ?4",
                    params![flow, project, trigger, input],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = kept {
                return Ok(id);
            }
            let id = format!("{HELD_PREFIX}{}", new_id());
            let mut start = raw.clone();
            // Made in the background when its flow comes: nobody waits on that call. Its id is
            // the start's command id, so a start made again after a restart is the same run.
            start["wait"] = json!(false);
            start["command_id"] = json!(id);
            tx.execute(
                "INSERT INTO held_flow_starts
                   (held_id, flow_id, project_id, trigger, input, raw, principal, held_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    flow,
                    project,
                    trigger,
                    input,
                    start.to_string(),
                    principal,
                    now
                ],
            )?;
            Ok(id)
        })
    }

    /// Makes each kept store flow start whose flow no longer may come: it starts, or says why it
    /// cannot, as a start now would. Each is made once.
    pub(crate) fn start_held_shared_flows(&self) {
        let flows = self.shared_flows();
        let kept = self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT held_id, flow_id, raw, principal FROM held_flow_starts
                 ORDER BY held_at, held_id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        let kept = match kept {
            Ok(kept) => kept,
            Err(e) => {
                tracing::warn!(error = %e, "kept flow starts were not read");
                return;
            }
        };
        for (id, flow, raw, principal) in kept {
            if still_coming(&flows, &flow) {
                continue;
            }
            let raw: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            match self.shared_flow_run_holding(&flows, raw, &principal, false) {
                Ok(answer) if answer["skipped"] == true => {
                    tracing::info!(flow = %flow, reason = %answer["reason"], "a kept flow start did not start");
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(flow = %flow, error = %e, "a kept flow start failed"),
            }
            // After the start: one made again after a restart before this is the same run.
            let dropped = self.tx(|tx| {
                tx.execute("DELETE FROM held_flow_starts WHERE held_id = ?1", [&id])?;
                Ok(())
            });
            if let Err(e) = dropped {
                tracing::warn!(error = %e, "a kept flow start was not dropped");
            }
        }
    }

    /// `workflow.cancel` of a kept store flow start: it never starts.
    pub(crate) fn cancel_held_start(&self, id: &str) -> Result<Value> {
        let dropped =
            self.tx(|tx| Ok(tx.execute("DELETE FROM held_flow_starts WHERE held_id = ?1", [id])?))?;
        if dropped == 0 {
            return Err(WorkflowError::not_found(format!("no kept flow start {id}")));
        }
        Ok(json!({"workflow_id": id, "status": "cancelled", "tasks_cancelled": 0}))
    }
}
