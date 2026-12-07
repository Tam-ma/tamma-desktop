//! `workflow.timing`: where one run's wall time went (agent, tools, the person, repairs, Tamma's
//! own steps, unexplained), per phase and step, with its delays, turns and answers. Read from
//! the event store only (see [`crate::run_timing`]); nothing is written.
//!
//! The read stays bounded: the run's own tagged events, then its project's events of the
//! model's types between its first event and its end (turn records and audits carry the run id
//! in their payload, not as a tag), the chats and side records those name, and, when a chat
//! message started the run, the same from that message on. The reply is bounded too (see
//! [`crate::run_timing::Truncated`]).

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use tamma_core::{ErrorCode, EventFilter, EventType, Seq, StoredEvent, Tag};
use tamma_store::{EventQuery, Store};

use super::router::{params, ServerState};
use super::rpc::RpcError;
use crate::run_timing::{build, request, RunIds, END_TYPES, TYPES};

pub(crate) const METHOD: &str = "workflow.timing";

/// Most turn records read after a run's end (a turn still running when it ended).
const TAIL_TURN_RECORDS: usize = 128;

/// Longest workflow id accepted.
const MAX_ID_CHARS: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    workflow_id: String,
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let p: Params = params(raw)?;
    let store = state.store.clone();
    match tokio::task::spawn_blocking(move || call(&store, &p.workflow_id)).await {
        Ok(r) => r,
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "timing task failed")),
    }
}

fn internal(e: impl std::fmt::Display) -> RpcError {
    RpcError::new(ErrorCode::Internal, e.to_string())
}

fn types(only: &[&str]) -> Vec<EventType> {
    only.iter()
        .map(|t| EventType::parse(t).expect("run timing event types are valid"))
        .collect()
}

/// Every event matching `filter` in `(after, through]`.
fn read_all(
    store: &Store,
    filter: &EventFilter,
    after: Seq,
    through: Option<Seq>,
) -> Result<Vec<StoredEvent>, RpcError> {
    let mut out = Vec::new();
    let mut cursor = after;
    loop {
        let mut q = EventQuery::after(cursor);
        q.filter = filter.clone();
        q.through_seq = through;
        let page = store.read_page(&q).map_err(internal)?;
        out.extend(page.events);
        if !page.has_more || page.next_after_seq <= cursor {
            return Ok(out);
        }
        cursor = page.next_after_seq;
    }
}

pub(crate) fn call(store: &Store, workflow_id: &str) -> Result<Value, RpcError> {
    let wf = workflow_id.trim();
    if wf.is_empty() || wf.chars().count() > MAX_ID_CHARS {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "workflow_id must be 1 to 200 characters",
        ));
    }
    let all = types(TYPES);
    let tagged_by = |key: &str, value: &str| -> Result<EventFilter, RpcError> {
        Ok(EventFilter {
            types: all.clone(),
            tags: vec![Tag::new(key, value)
                .map_err(|e| RpcError::new(ErrorCode::InvalidParams, e.to_string()))?],
        })
    };
    let mut events = read_all(store, &tagged_by("workflowId", wf)?, Seq::ZERO, None)?;
    let not_found = || RpcError::new(ErrorCode::NotFound, format!("no run `{wf}` in the events"));
    let first = events.first().ok_or_else(not_found)?.seq;
    let started = events
        .iter()
        .find(|e| e.event_type.as_str() == "WORKFLOW.RUN.STARTED")
        .ok_or_else(not_found)?;
    let project = started.tag("projectId").map(str::to_owned);
    let through = last_end(wf, &events);
    let before = |s: Seq| Seq::new(s.get().saturating_sub(1)).unwrap_or(Seq::ZERO);

    // Turn records, audits and the chat's events carry the run in their payload, not as a
    // tag: read the run's project over the run's time, and the chats and side records
    // (`{wf}:completion`, a project's test command card) it names.
    let window = |after: Seq, upto: Option<Seq>| -> Result<Vec<StoredEvent>, RpcError> {
        let mut out = match &project {
            Some(p) => read_all(store, &tagged_by("projectId", p)?, after, upto)?,
            None => read_all(
                store,
                &EventFilter {
                    types: all.clone(),
                    tags: Vec::new(),
                },
                after,
                upto,
            )?,
        };
        let mut side: BTreeSet<String> = BTreeSet::new();
        for e in &out {
            let ids = [
                e.tag("workflowId"),
                e.payload.get("agent_id").and_then(Value::as_str),
            ];
            for id in ids.into_iter().flatten() {
                if id != wf && (id.starts_with(&format!("{wf}:")) || !id.starts_with("wf-")) {
                    side.insert(id.to_owned());
                }
            }
        }
        for id in side {
            out.extend(read_all(
                store,
                &tagged_by("workflowId", &id)?,
                after,
                upto,
            )?);
        }
        Ok(out)
    };
    events.extend(window(before(first), through)?);
    // A turn still running when the run ended is recorded after the end: the project's turn
    // records just after it, up to a fixed number.
    if let (Some(end), Some(p)) = (through, &project) {
        let mut q = EventQuery::after(end);
        q.filter = EventFilter {
            types: types(&["COST.TURN.RECORDED"]),
            tags: vec![Tag::new("projectId", p)
                .map_err(|e| RpcError::new(ErrorCode::InvalidParams, e.to_string()))?],
        };
        q.limit = TAIL_TURN_RECORDS;
        events.extend(store.read_page(&q).map_err(internal)?.events);
    }
    // The chat message that started the run comes before its first event.
    // The chat that asked for the run comes before its first event: its messages, the start
    // card and earlier starts in the project, then the events from its first message on.
    let started_by_chat = events.iter().any(|e| {
        e.event_type.as_str() == "ORC.TOOL.COMPLETED"
            && e.payload.get("workflowId").and_then(Value::as_str) == Some(wf)
    });
    if started_by_chat {
        let mut chat = read_all(
            store,
            &EventFilter {
                types: types(&[
                    "ORC.MESSAGE.SUBMITTED",
                    "ORC.TOOL.APPROVAL_REQUIRED",
                    "ORC.TOOL.COMPLETED",
                ]),
                tags: project
                    .as_deref()
                    .map(|p| Tag::new("projectId", p))
                    .transpose()
                    .map_err(|e| RpcError::new(ErrorCode::InvalidParams, e.to_string()))?
                    .into_iter()
                    .collect(),
            },
            Seq::ZERO,
            Some(first),
        )?;
        chat.extend(events.iter().cloned());
        chat.sort_by_key(|e| e.seq);
        chat.dedup_by_key(|e| e.seq);
        let refs: Vec<&StoredEvent> = chat.iter().collect();
        // From the thread's first message, or the card when the message isn't stored.
        let lead = request(wf, &refs)
            .and_then(|r| {
                let card = r.card.map(|c| c.seq);
                r.thread
                    .first()
                    .map(|m| m.seq)
                    .into_iter()
                    .chain(card)
                    .min()
            })
            .filter(|s| *s < first);
        if let Some(lead) = lead {
            events.extend(window(before(lead), Some(before(first)))?);
        }
    }
    events.extend(acts_of_threads(store, wf, first, &events)?);
    events.sort_by_key(|e| e.seq);
    events.dedup_by_key(|e| e.seq);
    let timing = build(wf, &events).ok_or_else(not_found)?;
    serde_json::to_value(timing).map_err(internal)
}

/// The act events of the run's own threads the read events name (the run itself, its turns'
/// threads and sub-threads), over the same span: act events are tagged with their thread only.
/// `seed` is one of the events' seqs.
fn acts_of_threads(
    store: &Store,
    wf: &str,
    seed: Seq,
    events: &[StoredEvent],
) -> Result<Vec<StoredEvent>, RpcError> {
    let (first, last) = events
        .iter()
        .fold((seed, seed), |(lo, hi), e| (lo.min(e.seq), hi.max(e.seq)));
    let acts: Vec<&str> = TYPES
        .iter()
        .copied()
        .filter(|t| t.starts_with("ACT."))
        .collect();
    // Only the run's own threads: the project read names other runs' too.
    let own = RunIds::of(wf, events);
    let threads: BTreeSet<&str> = events
        .iter()
        .flat_map(|e| {
            ["agent_id", "sub_thread_id", "subThreadId"]
                .map(|k| e.payload.get(k).and_then(Value::as_str))
        })
        .flatten()
        .filter(|id| own.contains(id))
        .chain([wf])
        .collect();
    let mut out = Vec::new();
    let from = Seq::new(first.get().saturating_sub(1)).unwrap_or(Seq::ZERO);
    for thread in threads {
        // A record naming no thread (an empty id) has nothing to read.
        let Ok(tag) = Tag::new("threadId", thread) else {
            continue;
        };
        let filter = EventFilter {
            types: types(&acts),
            tags: vec![tag],
        };
        out.extend(read_all(store, &filter, from, Some(last))?);
    }
    Ok(out)
}

/// The run's last end event with no resume after it, or `None` while it runs.
fn last_end(wf: &str, events: &[StoredEvent]) -> Option<Seq> {
    let mut end = None;
    for e in events
        .iter()
        .filter(|e| e.payload.get("workflow_id").and_then(Value::as_str) == Some(wf))
    {
        let ty = e.event_type.as_str();
        if END_TYPES.iter().any(|(t, _)| *t == ty) {
            end = end.or(Some(e.seq));
        } else if ty == "WORKFLOW.RUN.RESUMED" {
            end = None;
        }
    }
    end
}

#[cfg(test)]
#[path = "tests/run_timing.rs"]
mod tests;
