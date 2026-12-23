//! A stage whose prompt the store is still downloading waits for it, with no limit, until it is
//! here or the person cancels the run. It never runs on another prompt and never fails for
//! it. While it waits, the chat of its project says why in one line; when it goes on, nothing
//! more is said.
//!
//! Every kind of run waits the same way: its drive stops where it is, the run keeps its status,
//! and the run's id is kept here with the store keys it waits for. Each time the store's
//! prompts change ([`Workflows::set_store_prompts`]) the runs whose prompts all came are driven
//! again. After a restart the recovery drives them again, and they wait again if they must.
//! A start of a store flow whose definition is still downloading is kept the same way and
//! started when the definition comes ([`Workflows::set_shared_flows`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::error::WorkflowError;
use crate::events::ev;
use crate::flow_store::LoadedPrompts;
use crate::orc::{ensure_orc, record_message, OrcMessage};
use crate::service::{lock, Workflows};

/// How the prompt store answers this computer, as the line in the chat says it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum PromptStoreLink {
    /// The prompts are coming.
    #[default]
    Downloading,
    /// The store cannot be reached: this computer may be offline.
    Offline,
    /// The store is reached and does not give the prompts (an error answer, a file that is not
    /// whole, a secure connection that fails).
    Failing,
}

impl PromptStoreLink {
    /// The kind of the chat message, which Desktop shows in the person's language.
    pub fn kind(self) -> &'static str {
        match self {
            PromptStoreLink::Downloading => "prompts.downloading",
            PromptStoreLink::Offline => "prompts.offline",
            PromptStoreLink::Failing => "prompts.failing",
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
        }
    }
}

/// Called when a run starts to wait, so the host fetches what it waits for now.
pub type PromptWaitHook = Arc<dyn Fn() + Send + Sync>;

/// A run that waits for prompts.
#[derive(Debug, Clone)]
struct Wait {
    project_id: String,
    keys: BTreeSet<String>,
}

/// A store flow start kept until its definition is here.
#[derive(Debug, Clone)]
pub(crate) struct HeldStart {
    pub(crate) raw: Value,
    pub(crate) principal: String,
}

/// What waits for the prompt store, in this process.
#[derive(Default)]
pub(crate) struct PromptWaits {
    runs: Mutex<BTreeMap<String, Wait>>,
    link: Mutex<PromptStoreLink>,
    /// The lines said in each project's chat during its current wait.
    said: Mutex<BTreeSet<(String, PromptStoreLink)>>,
    hook: Mutex<Option<PromptWaitHook>>,
    /// Store flow starts by `(flow id, project id, trigger)`: a second one while the first
    /// waits is the same start.
    pub(crate) held_starts: Mutex<BTreeMap<(String, String, String), HeldStart>>,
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

/// Whether the store's prompts now hold, or no longer list, each of `keys`: what answers now is
/// what answers.
fn arrived(loaded: &LoadedPrompts, keys: &BTreeSet<String>) -> bool {
    loaded.seq.is_some() && keys.iter().all(|k| !loaded.downloading.contains(k))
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

    /// The store keys waiting runs need, to be fetched before the others.
    pub fn wanted_prompts(&self) -> BTreeSet<String> {
        lock(&self.prompt_waits.runs)
            .values()
            .flat_map(|w| w.keys.iter().cloned())
            .collect()
    }

    /// Whether any run waits for prompts.
    pub fn waits_for_prompts(&self) -> bool {
        !lock(&self.prompt_waits.runs).is_empty()
    }

    /// How the prompt store answered last.
    pub fn prompt_store_link(&self) -> PromptStoreLink {
        *lock(&self.prompt_waits.link)
    }

    /// Says how the prompt store answers now. A change while runs wait is said in their
    /// projects' chats, once each.
    pub fn set_prompt_store_link(&self, link: PromptStoreLink) {
        let changed = std::mem::replace(&mut *lock(&self.prompt_waits.link), link) != link;
        if !changed {
            return;
        }
        let projects: BTreeSet<String> = lock(&self.prompt_waits.runs)
            .values()
            .map(|w| w.project_id.clone())
            .collect();
        for project in projects {
            self.say_prompt_line(&project, link);
        }
    }

    /// Parks run `run_id` of `project_id` until the prompts `e` waits for are here, and says why
    /// in the project's chat. The run's drive stops; nothing about the run is changed.
    pub(crate) fn wait_for_prompts(&self, run_id: &str, project_id: &str, e: &WorkflowError) {
        let keys = keys_of(e);
        // Came in the meantime: driven again at once.
        if arrived(&self.store_prompts(), &keys) {
            self.kick(run_id);
            return;
        }
        tracing::info!(run_id, keys = ?keys, "a stage waits for prompts still downloading");
        lock(&self.prompt_waits.runs).insert(
            run_id.to_owned(),
            Wait {
                project_id: project_id.to_owned(),
                keys,
            },
        );
        let link = *lock(&self.prompt_waits.link);
        self.say_prompt_line(project_id, link);
        let hook = lock(&self.prompt_waits.hook).clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Drives again each run whose prompts all came with `loaded`.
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
            let waiting: BTreeSet<&String> = runs.values().map(|w| &w.project_id).collect();
            // A project with no run left waiting: its next wait is said again.
            lock(&self.prompt_waits.said).retain(|(project, _)| waiting.contains(project));
            ready
        };
        for id in ready {
            tracing::info!(run_id = %id, "the prompts a stage waited for are here");
            self.kick(&id);
        }
    }

    /// Says `link`'s line in `project_id`'s chat, once during its wait.
    fn say_prompt_line(&self, project_id: &str, link: PromptStoreLink) {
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

    /// Keeps a store flow start whose definition is still downloading, to start it when the
    /// definition is here.
    pub(crate) fn hold_shared_flow_start(&self, raw: &Value, principal: &str) {
        let field = |k: &str| raw[k].as_str().unwrap_or_default().to_owned();
        let mut raw = raw.clone();
        // Started in the background when its flow comes: nobody waits on that call.
        raw["wait"] = json!(false);
        lock(&self.prompt_waits.held_starts).insert(
            (field("flow_id"), field("project_id"), field("trigger")),
            HeldStart {
                raw,
                principal: principal.to_owned(),
            },
        );
    }

    /// Starts each kept store flow start whose definition is no longer downloading: it starts,
    /// or says why it cannot, as a start now would.
    pub(crate) fn start_held_shared_flows(&self) {
        let flows = self.shared_flows();
        let due: Vec<HeldStart> = {
            let mut held = lock(&self.prompt_waits.held_starts);
            let due: Vec<_> = held
                .keys()
                .filter(|(flow, ..)| !still_coming(&flows, flow))
                .cloned()
                .collect();
            due.iter().filter_map(|k| held.remove(k)).collect()
        };
        for start in due {
            match self.shared_flow_run_in(&flows, start.raw, &start.principal) {
                Ok(answer) if answer["skipped"] == true => {
                    tracing::info!(flow = %answer["flow_id"], reason = %answer["reason"], "a kept flow start did not start");
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(error = %e, "a kept flow start failed"),
            }
        }
    }
}
