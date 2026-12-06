//! `workflow.timing`: where one run's wall time went (agent, tools, the person, repairs, Tamma's
//! own steps, unexplained), per phase and step, with its delays, turns and answers. Read from
//! the event store only (see [`crate::run_timing`]); nothing is written.
//!
//! The read stays bounded: the run's own tagged events, then every event of the model's types
//! between its first event and its end (turn records and audits carry the run id in their
//! payload, not as a tag), and, when a chat message started the run, the events from that
//! message on.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use tamma_core::{ErrorCode, EventFilter, EventType, Seq, StoredEvent, Tag};
use tamma_store::{EventQuery, Store};

use super::router::{params, ServerState};
use super::rpc::RpcError;
use crate::run_timing::{build, TYPES};

pub(crate) const METHOD: &str = "workflow.timing";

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
    let tag = Tag::new("workflowId", wf)
        .map_err(|e| RpcError::new(ErrorCode::InvalidParams, e.to_string()))?;
    let tagged = read_all(
        store,
        &EventFilter {
            types: all.clone(),
            tags: vec![tag],
        },
        Seq::ZERO,
        None,
    )?;
    let not_found = || RpcError::new(ErrorCode::NotFound, format!("no run `{wf}` in the events"));
    let first = tagged.first().ok_or_else(not_found)?.seq;
    const ENDS: &[&str] = &[
        "WORKFLOW.RUN.COMPLETED",
        "WORKFLOW.RUN.FAILED",
        "WORKFLOW.RUN.CANCELLED",
        "WORKFLOW.RUN.NOT_DONE",
    ];
    // A finished run ends at its end event; a running one reads up to the head.
    let through = tagged
        .iter()
        .find(|e| ENDS.contains(&e.event_type.as_str()))
        .map(|e| e.seq);
    let before = |s: Seq| Seq::new(s.get().saturating_sub(1)).unwrap_or(Seq::ZERO);
    let every = EventFilter {
        types: all,
        tags: Vec::new(),
    };
    let mut events = read_all(store, &every, before(first), through)?;
    // The chat message that started the run comes before its first event.
    let message_id = events
        .iter()
        .find(|e| {
            e.event_type.as_str() == "ORC.TOOL.COMPLETED"
                && e.payload.get("workflowId").and_then(Value::as_str) == Some(wf)
        })
        .and_then(|e| e.payload.get("messageId").and_then(Value::as_str))
        .map(str::to_owned);
    if let Some(id) = message_id {
        let messages = read_all(
            store,
            &EventFilter {
                types: types(&["ORC.MESSAGE.SUBMITTED"]),
                tags: Vec::new(),
            },
            Seq::ZERO,
            Some(first),
        )?;
        let message = messages
            .iter()
            .rev()
            .find(|e| e.payload.get("messageId").and_then(Value::as_str) == Some(id.as_str()));
        if let Some(m) = message.filter(|m| m.seq < first) {
            let mut lead = read_all(store, &every, before(m.seq), Some(before(first)))?;
            lead.append(&mut events);
            events = lead;
        }
    }
    let timing = build(wf, &events).ok_or_else(not_found)?;
    serde_json::to_value(timing).map_err(internal)
}

#[cfg(test)]
#[path = "tests/run_timing.rs"]
mod tests;
