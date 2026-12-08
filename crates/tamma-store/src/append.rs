//! The DCB commit protocol, executed on the writer thread.
//!
//! Inside one `BEGIN IMMEDIATE` transaction:
//! 1. look up the `(principal, command_id)` receipt — same digest replays it, a different
//!    digest is an ID-reuse error;
//! 2. check the Dynamic Consistency Boundary: no event matching any selector may exist beyond
//!    the command's observed head (this also catches the *first* event of an empty scope);
//! 3. append events and tags (sealing scoped payloads) and fold projections, then pin
//!    referenced blobs once per owner the append links them to, and persist the receipt;
//! 4. commit. Only then does the caller see a response or subscribers see a hint.
//!
//! A definitive boundary conflict commits a receipt alone, so a retried command reports the
//! same conflict instead of silently succeeding later.

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use tamma_core::command::Boundary;
use tamma_core::{CommandId, NewEvent, PrincipalId, RequestDigest, Seq, StoredEvent};
use uuid::Uuid;

use crate::blob::is_valid_digest;
use crate::error::{Result, StoreError};
use crate::shred::{self, Keyring, Sealer};
use crate::{projection, query};

/// Most events a single command may append.
pub const MAX_EVENTS_PER_APPEND: usize = 256;
/// Most blobs a single command may reference.
pub const MAX_BLOB_REFS_PER_APPEND: usize = 64;

/// Idempotency identity of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandIdentity {
    pub principal: PrincipalId,
    pub command_id: CommandId,
    pub digest: RequestDigest,
}

/// A request to append events atomically.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendRequest {
    /// `None` for internal, non-idempotent appends (no receipt is stored).
    pub command: Option<CommandIdentity>,
    pub boundary: Option<Boundary>,
    pub events: Vec<NewEvent>,
    /// Digests of blobs (already written via `put_blob`) that these events reference.
    pub blob_refs: Vec<String>,
}

impl AppendRequest {
    pub fn events(events: Vec<NewEvent>) -> Self {
        AppendRequest {
            command: None,
            boundary: None,
            events,
            blob_refs: Vec::new(),
        }
    }
}

/// What happened to a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ReceiptOutcome {
    Committed {
        first_seq: Seq,
        last_seq: Seq,
        event_ids: Vec<Uuid>,
    },
    /// The boundary moved: `conflicting_seq` is the first relevant event after the observed
    /// head and `head` is the latest committed seq, so the caller can refresh and decide.
    Conflict { conflicting_seq: Seq, head: Seq },
}

/// The durable result of a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<CommandId>,
    #[serde(flatten)]
    pub outcome: ReceiptOutcome,
    pub completed_at: String,
}

/// Returned by `append`.
#[derive(Debug, Clone, PartialEq)]
pub struct AppendOutcome {
    pub receipt: Receipt,
    /// `true` when this is a stored receipt replayed for a retried command.
    pub replayed: bool,
    /// Events appended by *this* call (empty on replay or conflict).
    pub events: Vec<StoredEvent>,
}

impl AppendOutcome {
    pub fn is_conflict(&self) -> bool {
        matches!(self.receipt.outcome, ReceiptOutcome::Conflict { .. })
    }
}

/// Validates and normalizes a request before it reaches the writer mailbox.
pub fn prepare(req: &mut AppendRequest) -> Result<()> {
    if req.events.is_empty() || req.events.len() > MAX_EVENTS_PER_APPEND {
        return Err(StoreError::Invalid(format!(
            "an append needs 1-{MAX_EVENTS_PER_APPEND} events"
        )));
    }
    for event in &mut req.events {
        event.validate()?;
        // The single choke point for every event: a payload carrying a secret value Tamma holds
        // or wrote is refused outright (never redacted and stored).
        // Decoded string leaves (escaping cannot hide a value), the serialized event, and the
        // fingerprints of secrets Tamma saved (so this still holds after a restart).
        if tamma_secrets::guard::json_has_secret(&serde_json::to_value(&*event)?) {
            return Err(StoreError::Invalid(
                "an event cannot contain a secret value".into(),
            ));
        }
        shred::check_reserved(&event.payload)?;
        shred::check_one_project(&event.tags, &event.payload)?;
        // `STORE.*` events (an erase's audit record) are written by the store itself only.
        if event.event_type.aggregate() == "STORE" {
            return Err(StoreError::Invalid(format!(
                "`{}` is recorded by the store itself",
                event.event_type
            )));
        }
    }
    if let Some(boundary) = &req.boundary {
        boundary.validate()?;
    }
    if req.blob_refs.len() > MAX_BLOB_REFS_PER_APPEND {
        return Err(StoreError::Invalid(format!(
            "at most {MAX_BLOB_REFS_PER_APPEND} blob references"
        )));
    }
    if let Some(bad) = req.blob_refs.iter().find(|d| !is_valid_digest(d)) {
        return Err(StoreError::Invalid(format!("invalid blob digest `{bad}`")));
    }
    req.blob_refs.sort();
    req.blob_refs.dedup();
    Ok(())
}

fn load_receipt(
    conn: &Connection,
    principal: &PrincipalId,
    command_id: &CommandId,
) -> Result<Option<(String, Receipt)>> {
    let row: Option<(String, String)> = conn
        .prepare_cached(
            "SELECT request_digest, response FROM command_receipts
             WHERE principal_id = ?1 AND command_id = ?2",
        )?
        .query_row(params![principal.as_str(), command_id.to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    row.map(|(digest, response)| Ok((digest, serde_json::from_str(&response)?)))
        .transpose()
}

/// Reads a stored receipt (for diagnostics and tests).
pub fn get_receipt(
    conn: &Connection,
    principal: &PrincipalId,
    command_id: &CommandId,
) -> Result<Option<Receipt>> {
    Ok(load_receipt(conn, principal, command_id)?.map(|(_, r)| r))
}

fn store_receipt(conn: &Connection, ident: &CommandIdentity, receipt: &Receipt) -> Result<()> {
    let (outcome, first, last) = match &receipt.outcome {
        ReceiptOutcome::Committed {
            first_seq,
            last_seq,
            ..
        } => (
            "committed",
            Some(first_seq.as_sql()),
            Some(last_seq.as_sql()),
        ),
        ReceiptOutcome::Conflict { .. } => ("conflict", None, None),
    };
    conn.prepare_cached(
        "INSERT INTO command_receipts
           (principal_id, command_id, request_digest, outcome, first_seq, last_seq, response,
            completed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?
    .execute(params![
        ident.principal.as_str(),
        ident.command_id.to_string(),
        ident.digest.as_str(),
        outcome,
        first,
        last,
        serde_json::to_string(receipt)?,
        receipt.completed_at,
    ])?;
    Ok(())
}

/// Adds `per_digest` references to each blob. An append takes one reference per owner it links
/// the blob to (see [`link_blobs`]), so `blobs.ref_count` always equals the references from
/// before `0006` plus the sum of the blob's `blob_scopes.ref_count`.
fn pin_blobs(conn: &Connection, digests: &[String], per_digest: usize) -> Result<()> {
    let delta = i64::try_from(per_digest).unwrap_or(i64::MAX);
    for digest in digests {
        let changed = conn
            .prepare_cached(
                "UPDATE blobs SET ref_count = ref_count + ?2
                 WHERE digest = ?1 AND evicted_at IS NULL",
            )?
            .execute(params![digest, delta])?;
        if changed == 0 {
            return Err(StoreError::BlobUnavailable {
                digest: digest.clone(),
                state: "missing or expired",
            });
        }
    }
    Ok(())
}

/// An appended event as its reducers and caller see it (plaintext), and the scope its stored
/// payload was sealed under.
pub(crate) struct Inserted {
    pub event: StoredEvent,
    pub scope_hash: Option<String>,
}

pub(crate) fn insert_event(
    conn: &Connection,
    event: &NewEvent,
    command: Option<&CommandIdentity>,
    default_correlation: Uuid,
    recorded_at: &str,
    sealer: &mut Sealer<'_>,
) -> Result<Inserted> {
    let event_id = Uuid::now_v7();
    let correlation_id = event.correlation_id.unwrap_or(default_correlation);
    let payload = if event.payload.is_null() {
        serde_json::Value::Object(Default::default())
    } else {
        event.payload.clone()
    };
    let (stored_payload, scope_hash) = sealer.seal(
        conn,
        event_id,
        event,
        &payload,
        command.map(|c| c.principal.as_str()),
    )?;
    conn.prepare_cached(
        "INSERT INTO dcb_events
           (event_id, type, schema_version, recorded_at, correlation_id, causation_id,
            command_id, principal_id, payload)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        event_id.to_string(),
        event.event_type.as_str(),
        event.schema_version,
        recorded_at,
        correlation_id.to_string(),
        event.causation_id.map(|u| u.to_string()),
        command.map(|c| c.command_id.to_string()),
        command.map(|c| c.principal.as_str().to_owned()),
        stored_payload,
    ])?;
    let seq = Seq::from_sql(conn.last_insert_rowid())?;
    let mut tag_stmt = conn.prepare_cached(
        "INSERT INTO dcb_event_tags (seq, tag_key, tag_value) VALUES (?1, ?2, ?3)",
    )?;
    for tag in &event.tags {
        tag_stmt.execute(params![seq.as_sql(), tag.key, tag.value])?;
    }
    Ok(Inserted {
        event: StoredEvent {
            seq,
            event_id,
            event_type: event.event_type.clone(),
            schema_version: event.schema_version,
            recorded_at: recorded_at.to_owned(),
            correlation_id,
            causation_id: event.causation_id,
            command_id: command.map(|c| c.command_id.as_uuid()),
            payload,
            tags: event.tags.clone(),
        },
        scope_hash,
    })
}

/// Records which scopes referenced each blob, and how often, so erasing a scope removes only
/// the blobs no one else references. Each scope among an append's events owns that append's
/// reference; an unscoped event's reference goes to [`shred::UNSCOPED_BLOB_OWNER`], which no
/// erase ever removes.
fn link_blobs(conn: &Connection, digests: &[String], scopes: &[String]) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "INSERT INTO blob_scopes (digest, scope_hash, ref_count) VALUES (?1, ?2, 1)
         ON CONFLICT (digest, scope_hash) DO UPDATE SET ref_count = ref_count + 1",
    )?;
    for digest in digests {
        for scope in scopes {
            stmt.execute(params![digest, scope])?;
        }
    }
    Ok(())
}

/// Runs the full commit protocol. The caller must have run [`prepare`].
pub(crate) fn commit(
    conn: &mut Connection,
    req: &AppendRequest,
    keys: &Keyring,
) -> Result<AppendOutcome> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if let Some(ident) = &req.command {
        if let Some((digest, receipt)) = load_receipt(&tx, &ident.principal, &ident.command_id)? {
            if digest != ident.digest.as_str() {
                return Err(StoreError::CommandIdReuse {
                    command_id: ident.command_id.to_string(),
                });
            }
            return Ok(AppendOutcome {
                receipt,
                replayed: true,
                events: Vec::new(),
            });
        }
    }

    let completed_at = tamma_core::now_rfc3339();
    let head = query::head(&tx)?;

    if let Some(boundary) = &req.boundary {
        let mut first_conflict: Option<Seq> = None;
        for selector in &boundary.selectors {
            if let Some(seq) = query::first_match(&tx, selector, boundary.after_seq, head)? {
                first_conflict = Some(first_conflict.map_or(seq, |s| s.min(seq)));
            }
        }
        if let Some(conflicting_seq) = first_conflict {
            let receipt = Receipt {
                command_id: req.command.as_ref().map(|c| c.command_id),
                outcome: ReceiptOutcome::Conflict {
                    conflicting_seq,
                    head,
                },
                completed_at,
            };
            if let Some(ident) = &req.command {
                store_receipt(&tx, ident, &receipt)?;
                tx.commit()?;
            }
            return Ok(AppendOutcome {
                receipt,
                replayed: false,
                events: Vec::new(),
            });
        }
    }

    let correlation = req
        .command
        .as_ref()
        .map_or_else(Uuid::now_v7, |c| c.command_id.as_uuid());
    let mut sealer = Sealer::new(keys);
    let mut stored = Vec::with_capacity(req.events.len());
    let mut scopes = Vec::new();
    for event in &req.events {
        let inserted = insert_event(
            &tx,
            event,
            req.command.as_ref(),
            correlation,
            &completed_at,
            &mut sealer,
        )?;
        projection::apply(&tx, &inserted.event)?;
        if let Some(scope) = inserted.scope_hash {
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        } else if !scopes.iter().any(|s| s == shred::UNSCOPED_BLOB_OWNER) {
            scopes.push(shred::UNSCOPED_BLOB_OWNER.to_owned());
        }
        stored.push(inserted.event);
    }
    // Every event either has a scope or adds the unscoped owner, so `scopes` is never empty.
    pin_blobs(&tx, &req.blob_refs, scopes.len())?;
    link_blobs(&tx, &req.blob_refs, &scopes)?;

    let (first_seq, last_seq) = match (stored.first(), stored.last()) {
        (Some(f), Some(l)) => (f.seq, l.seq),
        _ => {
            return Err(StoreError::Invalid(
                "an append needs at least one event".into(),
            ))
        }
    };
    let receipt = Receipt {
        command_id: req.command.as_ref().map(|c| c.command_id),
        outcome: ReceiptOutcome::Committed {
            first_seq,
            last_seq,
            event_ids: stored.iter().map(|e| e.event_id).collect(),
        },
        completed_at,
    };
    if let Some(ident) = &req.command {
        store_receipt(&tx, ident, &receipt)?;
    }
    tx.commit()?;
    sealer.publish();
    Ok(AppendOutcome {
        receipt,
        replayed: false,
        events: stored,
    })
}
