//! Where Tamma's own acts go in the daemon: the event store ([`tamma_core::act_own`]).
//!
//! The sink runs only on the act writer thread, and nothing recorded on that thread is kept, so
//! the store's own appends (its SQLite writes, its blob files) never record an act of their own.

use std::sync::Arc;

use tamma_core::act_own::{self, OwnEvent, SinkGuard};
use tamma_core::{EventType, NewEvent};
use tamma_store::{AppendRequest, Store};

/// Sends every own act to `store` until the guard drops.
pub(crate) fn install(store: Store) -> SinkGuard {
    act_own::install(
        Arc::new(move |batch: Vec<OwnEvent>| append(&store, batch)),
        level,
    )
}

/// The action's level in the shipped matrix.
fn level(action_id: &str) -> Option<u8> {
    tamma_decide::matrix::effective_level(action_id).map(|(level, _)| level)
}

/// One append for the whole batch (one transaction).
fn append(store: &Store, batch: Vec<OwnEvent>) {
    let mut events = Vec::with_capacity(batch.len());
    for e in batch {
        match new_event(e) {
            Ok(event) => events.push(event),
            Err(err) => tracing::warn!(error = %err, "dropping an invalid act event"),
        }
    }
    if events.is_empty() {
        return;
    }
    if let Err(err) = store.append(AppendRequest::events(events)) {
        tracing::warn!(error = %err, "the store refused Tamma's own act events");
    }
}

fn new_event(e: OwnEvent) -> Result<NewEvent, tamma_core::CoreError> {
    let mut event = NewEvent::new(EventType::parse(e.event_type)?, e.payload);
    for (k, v) in &e.tags {
        event = event.with_tag(k, v)?;
    }
    Ok(event)
}
