//! Client-side read model: the daemon's CQRS projections, hydrated from a cursor sync and kept
//! current by folding live `events.delta` batches.
//!
//! The fold mirrors the daemon reducer exactly (same aggregate → table mapping via
//! [`tamma_store::projection::spec_for`], RFC 7396 merge-patch of the payload into `state`,
//! `status` from the payload or `<action>_<status>`), so a delta-hydrated model and a
//! snapshot-hydrated model describe the same rows. The CLI never opens SQLite itself.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{json, Map, Value};
use tamma_core::event::tag_keys;
use tamma_core::{CommandId, EventFilter, EventType, NewEvent, Seq, StoredEvent};
use tamma_store::projection::{spec_for, ProjectionRow};
use tamma_store::{EventPage, EventQuery, Snapshot, SyncResponse};
use tammad::Client;

use crate::exit::{CliError, Exit};

pub const WORKFLOWS: &str = "workflows";
pub const APPROVALS: &str = "approvals";
pub const TASKS: &str = "tasks_inbox";
pub const PROVIDERS: &str = "provider_instances";
pub const USAGE: &str = "usage_windows";
pub const PROJECTS: &str = "projects";

/// Event type used to persist the autonomy dial (governed policy family, design §10).
pub const POLICY_EVENT: &str = "ACTION.POLICY.UPDATED";
/// Event type emitted by `governance.dial.set`.
pub const GOVERNANCE_POLICY_EVENT: &str = "POLICY.AUTONOMY.CHANGED";
/// `policy` payload field identifying the autonomy dial among policy updates.
pub const DIAL_POLICY: &str = "autonomy_dial";
/// Event recording a human decision on an approval.
pub const DECISION_EVENT: &str = "APPROVAL.RESPOND.COMPLETED";
/// Effective dial when nothing was ever set (matches `tamma_workflows::governance::DIAL_DEFAULT`).
pub const DEFAULT_DIAL: u8 = 75;
/// Valid dial range.
pub const DIAL_RANGE: std::ops::RangeInclusive<u8> = 0..=100;

/// Projected tables keyed by name, rows keyed by aggregate id.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Model {
    pub head: Seq,
    pub tables: BTreeMap<String, BTreeMap<String, ProjectionRow>>,
    /// Some table was truncated in the snapshot (more rows exist than were delivered).
    pub truncated: bool,
}

/// RFC 7396 JSON merge patch.
pub fn merge_patch(target: &mut Value, patch: &Value) {
    match patch {
        Value::Object(p) => {
            if !target.is_object() {
                *target = Value::Object(Map::new());
            }
            if let Value::Object(t) = target {
                for (k, v) in p {
                    if v.is_null() {
                        t.remove(k);
                    } else {
                        merge_patch(t.entry(k.clone()).or_insert(Value::Null), v);
                    }
                }
            }
        }
        other => *target = other.clone(),
    }
}

impl Model {
    /// Replaces the model with a compact snapshot.
    pub fn load_snapshot(&mut self, snapshot: &Snapshot) {
        self.tables.clear();
        self.truncated = false;
        for table in &snapshot.tables {
            self.truncated |= table.truncated;
            if table.rows.is_empty() {
                continue; // same shape as a delta-folded model
            }
            let rows = table
                .rows
                .iter()
                .map(|r| (r.id.clone(), r.clone()))
                .collect();
            self.tables.insert(table.name.clone(), rows);
        }
        self.head = snapshot.head;
    }

    /// Applies one cursor-sync result.
    pub fn apply_sync(&mut self, sync: &SyncResponse) {
        match sync {
            SyncResponse::Delta { events, high_water } => {
                events.iter().for_each(|e| self.apply_event(e));
                self.head = self.head.max(*high_water);
            }
            SyncResponse::Snapshot {
                snapshot,
                high_water,
                ..
            } => {
                self.load_snapshot(snapshot);
                self.head = *high_water;
            }
        }
    }

    /// Folds one committed event (no-op for aggregates without a read model).
    pub fn apply_event(&mut self, event: &StoredEvent) {
        self.head = self.head.max(event.seq);
        let Some(spec) = spec_for(event.event_type.aggregate()) else {
            return;
        };
        let Some(payload) = event.payload.as_object() else {
            return;
        };
        let Some(id) = payload.get(spec.id_column).and_then(Value::as_str) else {
            return;
        };
        let status = match payload.get("status") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => format!(
                "{}_{}",
                event.event_type.action().to_ascii_lowercase(),
                event.event_type.status().to_ascii_lowercase()
            ),
        };
        let table = self.tables.entry(spec.table.to_owned()).or_default();
        match table.get_mut(id) {
            Some(row) => {
                merge_patch(&mut row.state, &event.payload);
                row.status = status;
                row.last_seq = event.seq;
                row.updated_at = event.recorded_at.clone();
            }
            None => {
                let mut state = Value::Object(Map::new());
                merge_patch(&mut state, &event.payload);
                table.insert(
                    id.to_owned(),
                    ProjectionRow {
                        id: id.to_owned(),
                        status,
                        state,
                        created_seq: event.seq,
                        last_seq: event.seq,
                        updated_at: event.recorded_at.clone(),
                    },
                );
            }
        }
    }

    pub fn rows(&self, table: &str) -> impl Iterator<Item = &ProjectionRow> {
        self.tables.get(table).into_iter().flat_map(|t| t.values())
    }

    pub fn row(&self, table: &str, id: &str) -> Option<&ProjectionRow> {
        self.tables.get(table).and_then(|t| t.get(id))
    }

    /// Inbox items (approvals first, then tasks) filtered by a state pill.
    pub fn inbox(&self, filter: &StateFilter) -> Vec<InboxItem> {
        let mut items: Vec<InboxItem> = self
            .rows(APPROVALS)
            .map(|r| InboxItem::from_row("approval", r))
            .chain(self.rows(TASKS).map(|r| InboxItem::from_row("task", r)))
            .filter(|i| filter.matches(&i.state))
            .collect();
        // Oldest pending decision first.
        items.sort_by_key(|i| (i.kind != "approval", i.created_seq));
        items
    }

    /// Pending approvals only (what `/approve` and `/reject` act on).
    pub fn pending_decisions(&self) -> Vec<InboxItem> {
        self.inbox(&StateFilter::Pending)
            .into_iter()
            .filter(|i| i.kind == "approval")
            .collect()
    }

    /// Workflows / sub-threads, most recently active first.
    pub fn threads(&self) -> Vec<&ProjectionRow> {
        let mut rows: Vec<_> = self.rows(WORKFLOWS).collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.last_seq));
        rows
    }

    /// Display name of the active project, if any is projected.
    pub fn project_name(&self) -> Option<String> {
        self.rows(PROJECTS)
            .max_by_key(|r| r.last_seq)
            .map(|r| text(&r.state, &["name", "title"]).unwrap_or_else(|| r.id.clone()))
    }
}

/// First non-empty string among `keys` in `state`.
pub fn text(state: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| state.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// A decision has been taken (or withdrawn) and no longer needs a human.
pub fn is_resolved(status: &str) -> bool {
    matches!(
        status,
        "approved"
            | "rejected"
            | "accepted"
            | "revised"
            | "escalated"
            | "resolved"
            | "cancelled"
            | "canceled"
            | "expired"
            | "completed"
            | "done"
            | "skipped"
    ) || status.starts_with("respond_")
        || status.starts_with("resolve_")
        || status.ends_with("_cancelled")
        || status.ends_with("_failed")
}

/// The ten canonical inbox state pills shared with Desktop's Workflow Inbox.
pub const INBOX_PILLS: [&str; 10] = [
    "pending",
    "accepted",
    "revision_requested",
    "rejected",
    "escalated",
    "resolved",
    "cancelled",
    "expired",
    "failed",
    "all",
];

/// Canonical pill of one projected / Task View status (never `all`).
pub fn pill_for_status(status: &str) -> &'static str {
    match status {
        "approved" | "accepted" | "accept" => "accepted",
        "revised" | "revision_requested" | "request_revision" => "revision_requested",
        "rejected" | "reject" => "rejected",
        "escalated" | "escalate" => "escalated",
        "expired" => "expired",
        "cancelled" | "canceled" => "cancelled",
        "failed" => "failed",
        s if s.ends_with("_cancelled") => "cancelled",
        s if s.ends_with("_failed") => "failed",
        s if is_resolved(s) => "resolved",
        _ => "pending",
    }
}

/// Status of a live `task.inbox` row: pending/cancelled as-is, resolved by its response.
pub fn task_status(task: &Value) -> String {
    let state = task["state"].as_str().unwrap_or("pending");
    if state != "resolved" {
        return state.to_owned();
    }
    let response = task["response"]["response"]
        .as_str()
        .or_else(|| task["response"].as_str());
    match response {
        Some("accept") => "accepted".into(),
        Some("request_revision") => "revision_requested".into(),
        Some("reject") => "rejected".into(),
        Some("escalate") => "escalated".into(),
        _ => "resolved".into(),
    }
}

/// `--state` pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateFilter {
    /// Unresolved items (default).
    Pending,
    All,
    /// One of the canonical [`INBOX_PILLS`] other than `pending` / `all`.
    Pill(&'static str),
    /// Exact projected status.
    Exact(String),
}

impl StateFilter {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "pending" | "open" => StateFilter::Pending,
            "all" => StateFilter::All,
            other => match INBOX_PILLS.iter().find(|p| **p == other) {
                Some(p) => StateFilter::Pill(p),
                None => StateFilter::Exact(other.to_owned()),
            },
        }
    }

    pub fn matches(&self, status: &str) -> bool {
        match self {
            StateFilter::Pending => !is_resolved(status),
            StateFilter::All => true,
            StateFilter::Pill(p) => pill_for_status(status) == *p,
            StateFilter::Exact(s) => s == status,
        }
    }

    /// Value for `task.inbox.state` that is a superset of this filter.
    pub fn task_state(&self) -> &'static str {
        match self {
            StateFilter::Pending => "pending",
            StateFilter::Pill("cancelled") => "cancelled",
            _ => "all",
        }
    }
}

/// One inbox row as rendered by `tamma inbox` and the TUI.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InboxItem {
    pub id: String,
    pub kind: &'static str,
    pub state: String,
    /// Canonical state pill (see [`INBOX_PILLS`]).
    pub pill: &'static str,
    pub title: String,
    #[serde(rename = "workflowId", skip_serializing_if = "Option::is_none")]
    pub workflow_id: Option<String>,
    pub created_seq: Seq,
    pub last_seq: Seq,
    pub updated_at: String,
}

impl InboxItem {
    fn from_row(kind: &'static str, row: &ProjectionRow) -> Self {
        InboxItem {
            id: row.id.clone(),
            kind,
            pill: pill_for_status(&row.status),
            state: row.status.clone(),
            title: text(
                &row.state,
                &["title", "summary", "question", "kind", "name"],
            )
            .unwrap_or_default(),
            workflow_id: text(&row.state, &["workflow_id", "workflowId"]),
            created_seq: row.created_seq,
            last_seq: row.last_seq,
            updated_at: row.updated_at.clone(),
        }
    }
}

/// Hydrates the full projected state through one `events.subscribe` cursor sync from seq 0.
///
/// The daemon answers with every event when the history fits the replay window, or a compact
/// snapshot otherwise; either way the model ends up equal to the daemon's projections. The
/// subscription is released immediately.
pub async fn load(client: &mut Client) -> Result<Model, CliError> {
    let result = client
        .call("events.subscribe", json!({"after_seq": Seq::ZERO}))
        .await?;
    let sync: SyncResponse = serde_json::from_value(result["sync"].clone())
        .map_err(|e| CliError::internal(format!("unexpected sync response: {e}")))?;
    if let Some(id) = result["subscription_id"].as_u64() {
        let _ = client
            .call("events.unsubscribe", json!({"subscription_id": id}))
            .await;
    }
    let mut model = Model::default();
    model.apply_sync(&sync);
    Ok(model)
}

/// Pages through `events.replay` until `through` (or the head), calling `f` for every page.
pub async fn replay_pages(
    client: &mut Client,
    filter: EventFilter,
    after: Seq,
    through: Option<Seq>,
    max_events: Option<usize>,
    mut f: impl FnMut(&EventPage),
) -> Result<Seq, CliError> {
    let mut cursor = after;
    let mut seen = 0usize;
    loop {
        let remaining = max_events.map(|m| m.saturating_sub(seen));
        if remaining == Some(0) {
            return Ok(cursor);
        }
        let query = EventQuery {
            filter: filter.clone(),
            after_seq: cursor,
            through_seq: through,
            limit: remaining
                .unwrap_or(tamma_core::REPLAY_WINDOW)
                .min(tamma_core::REPLAY_WINDOW),
        };
        let value = client
            .call(
                "events.replay",
                serde_json::to_value(&query).map_err(|e| CliError::internal(e.to_string()))?,
            )
            .await?;
        let page: EventPage = serde_json::from_value(value)
            .map_err(|e| CliError::internal(format!("unexpected replay page: {e}")))?;
        seen += page.events.len();
        f(&page);
        if !page.has_more || page.next_after_seq <= cursor {
            return Ok(page.head);
        }
        cursor = page.next_after_seq;
    }
}

/// Effective autonomy dial and where it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dial {
    pub value: u8,
    /// `default` or `daemon` (persisted policy event).
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<Seq>,
    #[serde(rename = "documentType", skip_serializing_if = "Option::is_none")]
    pub document_type: Option<String>,
}

impl Dial {
    pub fn default_value() -> Self {
        Dial {
            value: DEFAULT_DIAL,
            source: "default".into(),
            seq: None,
            document_type: None,
        }
    }
}

/// Extracts a dial update from an event, if it is one for `document_type`.
pub fn dial_from_event(event: &StoredEvent, document_type: Option<&str>) -> Option<Dial> {
    if event.event_type.as_str() == GOVERNANCE_POLICY_EVENT {
        if document_type.is_some() {
            return None;
        }
        let value = event.payload.get("value").and_then(Value::as_u64)?;
        let value = u8::try_from(value)
            .ok()
            .filter(|v| DIAL_RANGE.contains(v))?;
        return Some(Dial {
            value,
            source: "daemon".into(),
            seq: Some(event.seq),
            document_type: None,
        });
    }
    if event.event_type.as_str() != POLICY_EVENT
        || event.payload.get("policy").and_then(Value::as_str) != Some(DIAL_POLICY)
    {
        return None;
    }
    let scope = event.payload.get("document_type").and_then(Value::as_str);
    if scope != document_type {
        return None;
    }
    let value = event.payload.get("value").and_then(Value::as_u64)?;
    let value = u8::try_from(value)
        .ok()
        .filter(|v| DIAL_RANGE.contains(v))?;
    Some(Dial {
        value,
        source: "daemon".into(),
        seq: Some(event.seq),
        document_type: document_type.map(str::to_owned),
    })
}

fn policy_filter() -> Result<EventFilter, CliError> {
    Ok(EventFilter {
        types: vec![
            EventType::parse(POLICY_EVENT)?,
            EventType::parse(GOVERNANCE_POLICY_EVENT)?,
        ],
        tags: Vec::new(),
    })
}

fn has_workflows(client: &Client) -> bool {
    client
        .ack
        .as_ref()
        .is_some_and(|a| a.capabilities.features.iter().any(|f| f == "workflows"))
}

/// Reads the effective dial (global, or a per-document override falling back to global).
/// Uses `governance.dial.get` as the single source of truth when workflows are enabled.
pub async fn read_dial(client: &mut Client, document_type: Option<&str>) -> Result<Dial, CliError> {
    if has_workflows(client) {
        if let Ok(v) = client.call("governance.dial.get", json!({})).await {
            let global_val = v["value"]
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .filter(|n| DIAL_RANGE.contains(n))
                .unwrap_or(DEFAULT_DIAL);
            let generation = v["policy_generation"].as_u64().unwrap_or(0);
            let global = Dial {
                value: global_val,
                source: if generation > 0 { "daemon" } else { "default" }.into(),
                seq: None,
                document_type: None,
            };
            if let Some(dt) = document_type {
                if let Some(overrides) = v
                    .pointer("/policy/documentOverrides")
                    .or_else(|| v.pointer("/policy/document_overrides"))
                    .and_then(Value::as_array)
                {
                    for row in overrides {
                        let key = row
                            .get("documentType")
                            .or_else(|| row.get("document_type"))
                            .and_then(Value::as_str);
                        if key == Some(dt) {
                            if let Some(val) = row
                                .get("autonomy")
                                .and_then(Value::as_u64)
                                .and_then(|n| u8::try_from(n).ok())
                                .filter(|n| DIAL_RANGE.contains(n))
                            {
                                return Ok(Dial {
                                    value: val,
                                    source: "daemon".into(),
                                    seq: None,
                                    document_type: Some(dt.to_owned()),
                                });
                            }
                        }
                    }
                }
                // Check legacy scoped event for non-contract document types.
                let mut scoped = None;
                replay_pages(client, policy_filter()?, Seq::ZERO, None, None, |page| {
                    for e in &page.events {
                        if let Some(d) = dial_from_event(e, Some(dt)) {
                            scoped = Some(d);
                        }
                    }
                })
                .await?;
                if let Some(d) = scoped {
                    return Ok(d);
                }
            }
            return Ok(global);
        }
    }
    let mut global = None;
    let mut scoped = None;
    replay_pages(client, policy_filter()?, Seq::ZERO, None, None, |page| {
        for e in &page.events {
            if let Some(d) = dial_from_event(e, None) {
                global = Some(d);
            }
            if let Some(dt) = document_type {
                if let Some(d) = dial_from_event(e, Some(dt)) {
                    scoped = Some(d);
                }
            }
        }
    })
    .await?;
    Ok(scoped.or(global).unwrap_or_else(Dial::default_value))
}

/// Builds the `command.submit` params for one event with a fresh UUIDv7 receipt id.
pub fn submit_params(
    event: NewEvent,
    boundary: Option<Value>,
) -> Result<(CommandId, Value), CliError> {
    let command_id = CommandId::generate();
    let mut params = json!({
        "command_id": command_id,
        "events": [serde_json::to_value(event).map_err(|e| CliError::internal(e.to_string()))?],
    });
    if let Some(b) = boundary {
        params["boundary"] = b;
    }
    Ok((command_id, params))
}

/// Submits a pending automation-level change request (`governance.dial.request`) that Tamma
/// Desktop presents as an approval card (`Allow` / `Deny`). Never mutates policy directly.
pub async fn request_dial_change(
    client: &mut Client,
    value: u8,
    document_type: Option<&str>,
) -> Result<Value, CliError> {
    if !DIAL_RANGE.contains(&value) {
        return Err(CliError::usage(format!(
            "dial must be between {} and {} (got {value})",
            DIAL_RANGE.start(),
            DIAL_RANGE.end()
        )));
    }
    let command_id = CommandId::generate().to_string();
    let mut params = json!({
        "value": value,
        "surface": "cli",
        "command_id": command_id,
    });
    if let Some(dt) = document_type {
        params["document_type"] = json!(dt);
    }
    Ok(client.call("governance.dial.request", params).await?)
}

/// Persists a new autonomy dial value through the daemon (`governance.dial.set`).
pub async fn set_dial(
    client: &mut Client,
    value: u8,
    document_type: Option<&str>,
) -> Result<Value, CliError> {
    if !DIAL_RANGE.contains(&value) {
        return Err(CliError::usage(format!(
            "dial must be between {} and {} (got {value})",
            DIAL_RANGE.start(),
            DIAL_RANGE.end()
        )));
    }
    if has_workflows(client) {
        if let Some(dt) = document_type {
            let current = client.call("governance.dial.get", json!({})).await?;
            let mut overrides = current
                .pointer("/policy/documentOverrides")
                .or_else(|| current.pointer("/policy/document_overrides"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Some(existing) = overrides.iter_mut().find(|row| {
                row.get("documentType")
                    .or_else(|| row.get("document_type"))
                    .and_then(Value::as_str)
                    == Some(dt)
            }) {
                existing["autonomy"] = json!(value);
            } else {
                overrides.push(json!({"documentType": dt, "autonomy": value}));
            }
            let command_id = CommandId::generate().to_string();
            match client
                .call(
                    "governance.dial.set",
                    json!({
                        "document_overrides": overrides,
                        "surface": "cli",
                        "command_id": command_id,
                    }),
                )
                .await
            {
                Ok(v) => return Ok(v),
                Err(e) if e.rpc().is_some_and(|r| r.code == -32602) => {
                    // Non-contract document type key; fall through to legacy scoped event.
                }
                Err(e) => return Err(CliError::from(e)),
            }
        } else {
            let command_id = CommandId::generate().to_string();
            return Ok(client
                .call(
                    "governance.dial.set",
                    json!({
                        "value": value,
                        "surface": "cli",
                        "command_id": command_id,
                    }),
                )
                .await?);
        }
    }
    let mut payload = json!({"policy": DIAL_POLICY, "value": value, "source": "cli"});
    if let Some(dt) = document_type {
        payload["document_type"] = json!(dt);
    }
    let mut event = NewEvent::new(EventType::parse(POLICY_EVENT)?, payload);
    if let Some(dt) = document_type {
        event = event.with_tag("documentType", dt)?;
    }
    let (_, params) = submit_params(event, None)?;
    Ok(client.call("command.submit", params).await?)
}

/// A human decision on a pending approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Reject,
}

impl Decision {
    pub fn status(self) -> &'static str {
        match self {
            Decision::Approve => "approved",
            Decision::Reject => "rejected",
        }
    }
}

/// Records a decision. The DCB boundary (`approvalId` tag after the row's last seq) makes the
/// first completion win: a concurrent decision from Desktop yields `Conflict` (exit 7).
pub async fn decide(
    client: &mut Client,
    item: &InboxItem,
    decision: Decision,
    feedback: Option<&str>,
) -> Result<Value, CliError> {
    if item.kind != "approval" {
        return Err(CliError::usage(format!(
            "`{}` is a {} item, not a decision",
            item.id, item.kind
        )));
    }
    if is_resolved(&item.state) {
        return Err(CliError::new(
            Exit::Conflict,
            format!("decision `{}` is already {}", item.id, item.state),
        ));
    }
    let mut payload = json!({
        "approval_id": item.id,
        "status": decision.status(),
        "decided_by": "cli",
    });
    if let Some(f) = feedback.filter(|f| !f.is_empty()) {
        payload["feedback"] = json!(f);
    }
    let mut event = NewEvent::new(EventType::parse(DECISION_EVENT)?, payload)
        .with_tag(tag_keys::APPROVAL_ID, &item.id)?;
    if let Some(wf) = &item.workflow_id {
        payload_workflow(&mut event, wf);
        event = event.with_tag(tag_keys::WORKFLOW_ID, wf)?;
    }
    let boundary = json!({
        "selectors": [{"tags": [{"key": tag_keys::APPROVAL_ID, "value": item.id}]}],
        "after_seq": item.last_seq,
    });
    let (_, params) = submit_params(event, Some(boundary))?;
    client
        .call("command.submit", params)
        .await
        .map_err(|e| match CliError::from(e) {
            err if err.exit == Exit::Conflict => CliError::new(
                Exit::Conflict,
                format!(
                    "decision `{}` changed concurrently (another surface already answered); \
                     refresh the inbox",
                    item.id
                ),
            ),
            err => err,
        })
}

fn payload_workflow(event: &mut NewEvent, workflow_id: &str) {
    if let Some(obj) = event.payload.as_object_mut() {
        obj.insert("workflow_id".into(), json!(workflow_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, ty: &str, payload: Value) -> StoredEvent {
        serde_json::from_value(json!({
            "seq": seq.to_string(),
            "event_id": "0190f5e2-0000-7000-8000-000000000000",
            "type": ty,
            "schema_version": 1,
            "recorded_at": "2026-11-28T00:00:00.000Z",
            "correlation_id": "0190f5e2-0000-7000-8000-000000000000",
            "payload": payload,
            "tags": [],
        }))
        .unwrap()
    }

    #[test]
    fn merge_patch_follows_rfc7396() {
        let mut t = json!({"a": 1, "b": {"c": 2, "d": 3}});
        merge_patch(&mut t, &json!({"a": null, "b": {"c": 9}, "e": [1]}));
        assert_eq!(t, json!({"b": {"c": 9, "d": 3}, "e": [1]}));
    }

    #[test]
    fn fold_mirrors_reducer_status_rules() {
        let mut m = Model::default();
        m.apply_event(&event(
            1,
            "APPROVAL.REQUEST.PENDING",
            json!({"approval_id": "ap-1", "title": "Merge PR", "workflow_id": "wf-1"}),
        ));
        let row = m.row(APPROVALS, "ap-1").unwrap();
        assert_eq!(row.status, "request_pending");
        assert_eq!(m.pending_decisions().len(), 1);
        m.apply_event(&event(
            2,
            DECISION_EVENT,
            json!({"approval_id": "ap-1", "status": "approved"}),
        ));
        let row = m.row(APPROVALS, "ap-1").unwrap();
        assert_eq!(row.status, "approved");
        assert_eq!(row.state["title"], "Merge PR");
        assert_eq!((row.created_seq.get(), row.last_seq.get()), (1, 2));
        assert!(m.pending_decisions().is_empty());
        assert_eq!(m.inbox(&StateFilter::All).len(), 1);
        assert_eq!(m.head.get(), 2);
        // Aggregates without a read model only advance the head.
        m.apply_event(&event(3, "LOG.WRITE.COMPLETED", json!({"line": "x"})));
        assert_eq!(m.head.get(), 3);
    }

    #[test]
    fn state_filter_pills() {
        assert!(StateFilter::parse("pending").matches("request_pending"));
        assert!(!StateFilter::parse("pending").matches("approved"));
        assert!(!StateFilter::parse("pending").matches("respond_completed"));
        assert!(StateFilter::parse("all").matches("approved"));
        assert!(StateFilter::parse("approved").matches("approved"));
        assert!(!StateFilter::parse("approved").matches("rejected"));
    }

    #[test]
    fn ten_canonical_pills() {
        assert_eq!(INBOX_PILLS.len(), 10);
        let cases = [
            ("approved", "accepted"),
            ("revised", "revision_requested"),
            ("rejected", "rejected"),
            ("escalated", "escalated"),
            ("respond_completed", "resolved"),
            ("request_cancelled", "cancelled"),
            ("expired", "expired"),
            ("run_failed", "failed"),
            ("request_pending", "pending"),
        ];
        for (status, pill) in cases {
            assert_eq!(pill_for_status(status), pill, "{status}");
            assert!(StateFilter::parse(pill).matches(status), "{status}");
        }
        assert_eq!(
            StateFilter::parse("accepted"),
            StateFilter::Pill("accepted")
        );
        assert!(StateFilter::parse("accepted").matches("approved"));
        assert!(!StateFilter::parse("accepted").matches("rejected"));
        assert_eq!(
            task_status(
                &json!({"state": "resolved", "response": {"response": "request_revision"}})
            ),
            "revision_requested"
        );
        assert_eq!(task_status(&json!({"state": "pending"})), "pending");
    }

    #[test]
    fn dial_events_are_scoped() {
        let global = event(5, POLICY_EVENT, json!({"policy": DIAL_POLICY, "value": 92}));
        let scoped = event(
            6,
            POLICY_EVENT,
            json!({"policy": DIAL_POLICY, "value": 70, "document_type": "prd"}),
        );
        assert_eq!(dial_from_event(&global, None).unwrap().value, 92);
        assert!(dial_from_event(&global, Some("prd")).is_none());
        assert_eq!(dial_from_event(&scoped, Some("prd")).unwrap().value, 70);
        assert!(dial_from_event(&scoped, None).is_none());
        let zero = event(7, POLICY_EVENT, json!({"policy": DIAL_POLICY, "value": 0}));
        assert_eq!(dial_from_event(&zero, None).unwrap().value, 0);
        let out_of_range = event(
            8,
            POLICY_EVENT,
            json!({"policy": DIAL_POLICY, "value": 101}),
        );
        assert!(dial_from_event(&out_of_range, None).is_none());
        let negative = event(9, POLICY_EVENT, json!({"policy": DIAL_POLICY, "value": -1}));
        assert!(dial_from_event(&negative, None).is_none());
    }
}
