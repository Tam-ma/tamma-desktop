//! Crypto-shredding: project and user events are sealed under per-scope data keys, reads open
//! them transparently, and erasing a scope makes its events unrecoverable tombstones while the
//! event log itself stays append-only.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use rusqlite::Connection;
use serde_json::{json, Value};
use tamma_core::{CommandId, EventFilter, Seq, StoredEvent};
use tamma_store::migrations;
use tamma_store::shred::{ERASED_FIELD, SEALED_FIELD, SHREDDED_EVENT};
use tamma_store::{
    AppendRequest, BlobLookup, EventQuery, ReplaySession, Retention, ShredScope, SnapshotReason,
    Store, StoreError, SyncResponse,
};

const ALPHA_MARKER: &str = "alpha-confidential-7f3e9c";
const BRAVO_MARKER: &str = "bravo-confidential-1d8a2b";
const USER_MARKER: &str = "user-confidential-5c4b0e";
const BLOB_MARKER: &[u8] = b"alpha-blob-confidential-0a9f";

fn all_events(store: &Store) -> Vec<StoredEvent> {
    let mut out = Vec::new();
    let mut after = Seq::ZERO;
    loop {
        let page = store.read_page(&EventQuery::after(after)).unwrap();
        out.extend(page.events);
        if !page.has_more {
            return out;
        }
        after = page.next_after_seq;
    }
}

fn raw_payload(fx: &Fixture, seq: Seq) -> Value {
    let conn = Connection::open(fx.db()).unwrap();
    let text: String = conn
        .query_row(
            "SELECT payload FROM dcb_events WHERE seq = ?1",
            [seq.as_sql()],
            |r| r.get(0),
        )
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The data key bytes of `scope`, read straight from the database.
fn dek(fx: &Fixture, scope: &str) -> Option<Vec<u8>> {
    let conn = Connection::open(fx.db()).unwrap();
    conn.query_row(
        "SELECT key_bytes FROM shred_keys WHERE scope = ?1",
        [scope],
        |r| r.get(0),
    )
    .ok()
}

/// Every byte SQLite keeps on disk for the store.
fn disk_bytes(fx: &Fixture) -> Vec<u8> {
    let mut out = Vec::new();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut p = fx.db().into_os_string();
        p.push(suffix);
        if let Ok(bytes) = std::fs::read(std::path::PathBuf::from(p)) {
            out.extend(bytes);
        }
    }
    out
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn project_event(project: &str, marker: &str) -> tamma_core::NewEvent {
    ev(
        "PROJECT.CREATE.COMPLETED",
        json!({"project_id": project, "name": marker, "repo_id": format!("repo-{project}")}),
        &[("projectId", project)],
    )
}

fn workflow_event(project: &str, wf: &str, marker: &str) -> tamma_core::NewEvent {
    ev(
        "WORKFLOW.START.COMPLETED",
        json!({"workflow_id": wf, "project_id": project, "note": marker}),
        &[("projectId", project), ("workflowId", wf)],
    )
}

fn user_append(store: &Store, events: Vec<tamma_core::NewEvent>, blob_refs: Vec<String>) {
    let params = json!({"n": CommandId::generate().to_string()});
    let out = store
        .append(AppendRequest {
            command: Some(command(CommandId::generate(), &params)),
            boundary: None,
            events,
            blob_refs,
        })
        .unwrap();
    assert!(!out.is_conflict());
}

fn table_has(fx: &Fixture, table: &str, id_col: &str, id: &str) -> bool {
    let conn = Connection::open(fx.db()).unwrap();
    conn.query_row(
        &format!("SELECT COUNT(*) FROM {table} WHERE {id_col} = ?1"),
        [id],
        |r| r.get::<_, i64>(0),
    )
    .unwrap()
        > 0
}

#[test]
fn project_and_user_events_are_sealed_at_rest_and_read_back_in_plaintext() {
    let fx = Fixture::new();
    let store = fx.open();
    let a = append_one(&store, project_event("A", ALPHA_MARKER));
    user_append(
        &store,
        vec![ev(
            "DEVICE.PAIR.COMPLETED",
            json!({"device_id": "d1", "label": USER_MARKER}),
            &[],
        )],
        vec![],
    );
    let plain = append_one(
        &store,
        ev("LOG.WRITE.COMPLETED", json!({"n": 1}), &[("repoId", "r")]),
    );

    // At rest: envelopes for scoped events, plaintext for unscoped daemon events.
    let raw = raw_payload(&fx, a);
    let env = &raw[SEALED_FIELD];
    assert_eq!(env["alg"], "xchacha20poly1305");
    assert_eq!(env["scope"], ShredScope::project("A").unwrap().hash());
    assert!(!raw.to_string().contains(ALPHA_MARKER));
    assert_eq!(raw_payload(&fx, plain), json!({"n": 1}));
    assert!(dek(&fx, "project:A").is_some());
    assert!(dek(&fx, &format!("user:{}", principal().as_str())).is_some());

    // Reads: page, sync, replay and historical state all see plaintext.
    let events = all_events(&store);
    assert_eq!(events[0].payload["name"], ALPHA_MARKER);
    assert_eq!(events[1].payload["label"], USER_MARKER);
    assert_eq!(events[2].payload, json!({"n": 1}));
    match store
        .sync(&EventFilter::tagged("projectId", "A").unwrap(), Seq::ZERO)
        .unwrap()
    {
        SyncResponse::Delta { events, .. } => assert_eq!(events[0].payload["name"], ALPHA_MARKER),
        other => panic!("expected delta, got {other:?}"),
    }
    let (snapshot, digest) = store.state_at(store.head().unwrap()).unwrap();
    assert_eq!(digest, store.projection_digest().unwrap());
    let projects = snapshot
        .tables
        .iter()
        .find(|t| t.name == "projects")
        .unwrap();
    assert_eq!(projects.rows[0].state["name"], ALPHA_MARKER);

    // Envelopes survive a restart (keys load from the database, not just memory).
    store.shutdown();
    let store = fx.open();
    assert_eq!(all_events(&store)[0].payload["name"], ALPHA_MARKER);
    assert_eq!(
        store.state_at(store.head().unwrap()).unwrap().1,
        store.projection_digest().unwrap()
    );
}

#[test]
fn reserved_payload_fields_are_refused() {
    let fx = Fixture::new();
    let store = fx.open();
    for field in [SEALED_FIELD, ERASED_FIELD] {
        let err = store
            .append(AppendRequest::events(vec![ev(
                "LOG.WRITE.COMPLETED",
                json!({ field: true }),
                &[],
            )]))
            .unwrap_err();
        assert!(matches!(err, StoreError::Invalid(_)), "{err}");
    }
    // Nobody forges an erase's audit record.
    let err = store
        .append(AppendRequest::events(vec![ev(
            SHREDDED_EVENT,
            json!({"scope_hash": "x"}),
            &[],
        )]))
        .unwrap_err();
    assert!(matches!(err, StoreError::Invalid(_)), "{err}");
}

#[test]
fn shredding_a_project_erases_it_on_disk_and_leaves_other_projects_intact() {
    let fx = Fixture::new();
    let store = fx.open();
    let blob = store.put_blob(BLOB_MARKER, Retention::Required).unwrap();
    // A's events reach the log by a command (with a receipt) that also references a blob.
    let params = json!({"p": "A"});
    let cmd = command(CommandId::generate(), &params);
    store
        .append(AppendRequest {
            command: Some(cmd.clone()),
            boundary: None,
            events: vec![
                project_event("A", ALPHA_MARKER),
                workflow_event("A", "wf-a", ALPHA_MARKER),
            ],
            blob_refs: vec![blob.digest.clone()],
        })
        .unwrap();
    append_one(&store, project_event("B", BRAVO_MARKER));
    append_one(&store, workflow_event("B", "wf-b", BRAVO_MARKER));
    let alpha_dek = dek(&fx, "project:A").unwrap();
    assert_eq!(alpha_dek.len(), 32);
    assert!(table_has(&fx, "projects", "project_id", "A"));
    assert!(store
        .receipt(&cmd.principal, &cmd.command_id)
        .unwrap()
        .is_some());
    let mut session = ReplaySession::new().unwrap();
    let (before, _) = session.state_at(&store, store.head().unwrap()).unwrap();
    assert!(before
        .tables
        .iter()
        .any(|t| t.rows.iter().any(|r| r.state["name"] == ALPHA_MARKER)));

    // Before the erase both A's projected plaintext and its key are on disk, so the checks
    // below are meaningful.
    store
        .checkpoint(tamma_store::CheckpointMode::Truncate)
        .unwrap();
    let disk = disk_bytes(&fx);
    assert!(contains(&disk, ALPHA_MARKER.as_bytes()));
    assert!(contains(&disk, &alpha_dek));

    let report = store.shred_project("A").unwrap();
    assert_eq!(report.scope_kind, "project");
    assert_eq!(report.scope_hash, ShredScope::project("A").unwrap().hash());
    assert!(report.key_destroyed);
    assert_eq!(report.events_erased, 2);
    assert_eq!(report.legacy_events_masked, 0);
    assert_eq!(report.receipts_deleted, 1);
    assert_eq!(report.blobs_deleted, 1);
    assert_eq!(report.projection_rows_removed, 2);
    assert!(report.compacted);

    // On disk: no plaintext of A anywhere, and the key bytes are gone.
    let disk = disk_bytes(&fx);
    assert!(
        !contains(&disk, ALPHA_MARKER.as_bytes()),
        "A's plaintext survived"
    );
    assert!(!contains(&disk, &alpha_dek), "A's data key survived");
    assert!(!contains(&disk, BLOB_MARKER));
    assert!(dek(&fx, "project:A").is_none());
    assert!(!fx
        .blobs()
        .join(&blob.digest[..2])
        .join(&blob.digest)
        .exists());
    assert_eq!(store.get_blob(&blob.digest).unwrap(), BlobLookup::Missing);
    assert!(store
        .receipt(&cmd.principal, &cmd.command_id)
        .unwrap()
        .is_none());
    assert!(!table_has(&fx, "projects", "project_id", "A"));
    assert!(!table_has(&fx, "workflows", "workflow_id", "wf-a"));
    assert!(table_has(&fx, "projects", "project_id", "B"));

    // Reads: A is a tombstone, B is intact, the audit event names counts only.
    let events = all_events(&store);
    let hash = report.scope_hash.clone();
    for e in events.iter().filter(|e| e.tag("projectId") == Some("A")) {
        assert_eq!(e.payload, json!({ERASED_FIELD: true, "scope": hash}));
    }
    let b: Vec<_> = events
        .iter()
        .filter(|e| e.tag("projectId") == Some("B"))
        .collect();
    assert_eq!(b.len(), 2);
    assert_eq!(b[0].payload["name"], BRAVO_MARKER);
    assert_eq!(b[1].payload["note"], BRAVO_MARKER);
    let audit = events.last().unwrap();
    assert_eq!(audit.event_type.as_str(), SHREDDED_EVENT);
    assert_eq!(audit.seq, report.audit_seq);
    assert_eq!(audit.payload["scope_hash"], report.scope_hash);
    assert_eq!(audit.payload["events_erased"], 2);
    assert!(!audit.payload.to_string().contains("\"A\""));

    // Replay and sync handle the mix of plaintext, sealed and erased events.
    let head = store.head().unwrap();
    let (snapshot, digest) = store.state_at(head).unwrap();
    assert_eq!(digest, store.projection_digest().unwrap());
    assert!(!serde_json::to_string(&snapshot)
        .unwrap()
        .contains(ALPHA_MARKER));
    let (resumed, resumed_digest) = session.state_at(&store, head).unwrap();
    assert_eq!(resumed_digest, digest, "a live replay session starts over");
    assert!(!serde_json::to_string(&resumed)
        .unwrap()
        .contains(ALPHA_MARKER));
    match store.sync(&EventFilter::all(), Seq::ZERO).unwrap() {
        SyncResponse::Delta { events, .. } => assert_eq!(events.len(), 5),
        other => panic!("expected delta, got {other:?}"),
    }

    // Still true after a restart.
    store.shutdown();
    let store = fx.open();
    let events = all_events(&store);
    assert_eq!(events[0].payload[ERASED_FIELD], true);
    assert_eq!(events[2].payload["name"], BRAVO_MARKER);

    // A project used again after its erase gets a new key; the old events stay erased.
    append_one(&store, project_event("A", "fresh"));
    let events = all_events(&store);
    assert_eq!(events[0].payload[ERASED_FIELD], true);
    assert_eq!(events.last().unwrap().payload["name"], "fresh");
    assert!(
        dek(&fx, "project:A").unwrap() != alpha_dek,
        "re-created scope must get a fresh data key"
    );
    assert_eq!(
        store.state_at(store.head().unwrap()).unwrap().1,
        store.projection_digest().unwrap()
    );
    store.shutdown();

    // The log itself was never rewritten, and still can't be.
    let conn = Connection::open(fx.db()).unwrap();
    for statement in [
        "DELETE FROM dcb_events",
        "UPDATE dcb_events SET payload = '{}'",
        "DELETE FROM dcb_event_tags",
        "UPDATE dcb_event_tags SET tag_value = 'x'",
    ] {
        let refused = conn.execute(statement, []).unwrap_err().to_string();
        assert!(refused.contains("append-only"), "{statement}: {refused}");
    }
}

#[test]
fn shredding_a_user_erases_their_events_projections_receipts_and_blobs() {
    let fx = Fixture::new();
    let store = fx.open();
    let blob = store.put_blob(BLOB_MARKER, Retention::Expendable).unwrap();
    user_append(
        &store,
        vec![ev(
            "DEVICE.PAIR.COMPLETED",
            json!({"device_id": "d1", "label": USER_MARKER}),
            &[],
        )],
        vec![blob.digest.clone()],
    );
    user_append(&store, vec![project_event("B", BRAVO_MARKER)], vec![]);
    let user_dek = dek(&fx, &format!("user:{}", principal().as_str())).unwrap();
    assert!(table_has(&fx, "paired_devices", "device_id", "d1"));

    let report = store.shred_user(&principal()).unwrap();
    assert_eq!(report.scope_kind, "user");
    assert_eq!(report.events_erased, 1);
    // Both of the person's receipts go, including the one for project B's event.
    assert_eq!(report.receipts_deleted, 2);
    assert_eq!(report.blobs_deleted, 1);
    assert_eq!(report.projection_rows_removed, 1);

    let disk = disk_bytes(&fx);
    assert!(!contains(&disk, USER_MARKER.as_bytes()));
    assert!(!contains(&disk, &user_dek));
    assert!(!table_has(&fx, "paired_devices", "device_id", "d1"));
    assert_eq!(store.get_blob(&blob.digest).unwrap(), BlobLookup::Missing);

    let events = all_events(&store);
    assert_eq!(events[0].payload[ERASED_FIELD], true);
    // Project B belongs to the project, not to the person: it stays.
    assert_eq!(events[1].payload["name"], BRAVO_MARKER);
    assert_eq!(
        store.state_at(store.head().unwrap()).unwrap().1,
        store.projection_digest().unwrap()
    );
}

#[test]
fn a_blob_shared_with_another_scope_is_kept() {
    let fx = Fixture::new();
    let store = fx.open();
    let blob = store.put_blob(BLOB_MARKER, Retention::Required).unwrap();
    for project in ["A", "B"] {
        store
            .append(AppendRequest {
                command: None,
                boundary: None,
                events: vec![project_event(project, "x")],
                blob_refs: vec![blob.digest.clone()],
            })
            .unwrap();
    }
    assert_eq!(store.shred_project("A").unwrap().blobs_deleted, 0);
    assert!(matches!(
        store.get_blob(&blob.digest).unwrap(),
        BlobLookup::Present(_)
    ));
    assert_eq!(store.shred_project("B").unwrap().blobs_deleted, 1);
    assert_eq!(store.get_blob(&blob.digest).unwrap(), BlobLookup::Missing);
}

#[test]
fn legacy_plaintext_rows_read_as_before_and_are_masked_once_their_scope_is_erased() {
    let fx = Fixture::new();
    let before_sealing = migrations::MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "0006_shred_keys")
        .unwrap();
    {
        let mut conn = Connection::open(fx.db()).unwrap();
        migrations::migrate_to(&mut conn, before_sealing).unwrap();
        conn.execute_batch(&format!(
            "INSERT INTO dcb_events (event_id, type, schema_version, recorded_at, correlation_id, payload)
             VALUES ('0190a0a0-0000-7000-8000-000000000001', 'PROJECT.CREATE.COMPLETED', 1,
                     '2026-01-01T00:00:00.000Z', '0190a0a0-0000-7000-8000-000000000002',
                     '{{\"project_id\":\"A\",\"name\":\"{ALPHA_MARKER}\"}}');
             INSERT INTO dcb_event_tags (seq, tag_key, tag_value) VALUES (1, 'projectId', 'A');
             INSERT INTO dcb_events (event_id, type, schema_version, recorded_at, correlation_id, payload)
             VALUES ('0190a0a0-0000-7000-8000-000000000003', 'PROJECT.CREATE.COMPLETED', 1,
                     '2026-01-01T00:00:00.000Z', '0190a0a0-0000-7000-8000-000000000004',
                     '{{\"project_id\":\"B\",\"name\":\"{BRAVO_MARKER}\"}}');
             INSERT INTO dcb_event_tags (seq, tag_key, tag_value) VALUES (2, 'projectId', 'B');"
        ))
        .unwrap();
    }
    let store = fx.open();
    // Old rows read exactly as before; new ones are sealed next to them.
    append_one(&store, workflow_event("A", "wf-a", ALPHA_MARKER));
    let events = all_events(&store);
    assert_eq!(events[0].payload["name"], ALPHA_MARKER);
    assert_eq!(events[1].payload["name"], BRAVO_MARKER);
    assert_eq!(events[2].payload["note"], ALPHA_MARKER);
    assert!(raw_payload(&fx, events[2].seq).get(SEALED_FIELD).is_some());
    // Replay folds the mix of legacy plaintext and sealed rows.
    let (snapshot, _) = store.state_at(store.head().unwrap()).unwrap();
    assert!(serde_json::to_string(&snapshot)
        .unwrap()
        .contains(BRAVO_MARKER));

    let report = store.shred_project("A").unwrap();
    assert_eq!(report.events_erased, 1);
    assert_eq!(report.legacy_events_masked, 1);
    let events = all_events(&store);
    assert_eq!(events[0].payload[ERASED_FIELD], true);
    assert_eq!(events[1].payload["name"], BRAVO_MARKER);
    assert_eq!(events[2].payload[ERASED_FIELD], true);
    assert_eq!(
        store.state_at(store.head().unwrap()).unwrap().1,
        store.projection_digest().unwrap()
    );
    // The mask is durable.
    store.shutdown();
    let store = fx.open();
    assert_eq!(all_events(&store)[0].payload[ERASED_FIELD], true);
}

#[test]
fn shredding_an_unknown_scope_is_harmless_and_audited() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(&store, project_event("B", BRAVO_MARKER));
    let report = store.shred_project("never-used").unwrap();
    assert!(!report.key_destroyed);
    assert_eq!(report.events_erased, 0);
    assert_eq!(all_events(&store)[0].payload["name"], BRAVO_MARKER);
    assert_eq!(
        all_events(&store).last().unwrap().event_type.as_str(),
        SHREDDED_EVENT
    );
    assert!(store.shred_project("").is_err());
}

fn blob_ref_count(fx: &Fixture, digest: &str) -> Option<i64> {
    let conn = Connection::open(fx.db()).unwrap();
    conn.query_row(
        "SELECT ref_count FROM blobs WHERE digest = ?1",
        [digest],
        |r| r.get(0),
    )
    .ok()
}

fn append_with_blob(store: &Store, event: tamma_core::NewEvent, digest: &str) {
    store
        .append(AppendRequest {
            command: None,
            boundary: None,
            events: vec![event],
            blob_refs: vec![digest.to_owned()],
        })
        .unwrap();
}

#[test]
fn a_blob_an_unscoped_event_references_outlives_the_erase() {
    let fx = Fixture::new();
    let store = fx.open();
    let blob = store.put_blob(BLOB_MARKER, Retention::Required).unwrap();
    append_with_blob(
        &store,
        ev("LOG.WRITE.COMPLETED", json!({"n": 1}), &[]),
        &blob.digest,
    );
    append_with_blob(&store, project_event("A", "x"), &blob.digest);
    assert_eq!(blob_ref_count(&fx, &blob.digest), Some(2));

    let report = store.shred_project("A").unwrap();
    assert_eq!(report.blobs_deleted, 0);
    assert!(matches!(
        store.get_blob(&blob.digest).unwrap(),
        BlobLookup::Present(_)
    ));
    // A's reference came off; the unscoped one is left.
    assert_eq!(blob_ref_count(&fx, &blob.digest), Some(1));
}

#[test]
fn a_blob_referenced_before_sealing_existed_outlives_the_erase() {
    let fx = Fixture::new();
    let before_sealing = migrations::MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "0006_shred_keys")
        .unwrap();
    let digest = tamma_store::blob::BlobFiles::new(fx.blobs())
        .unwrap()
        .write(BLOB_MARKER)
        .unwrap()
        .0;
    {
        let mut conn = Connection::open(fx.db()).unwrap();
        migrations::migrate_to(&mut conn, before_sealing).unwrap();
        // An event appended before sealing pinned the blob: one reference, no owner row.
        conn.execute(
            "INSERT INTO blobs (digest, size, retention_class, ref_count, created_at, last_access)
             VALUES (?1, ?2, 'required', 1, '2026-01-01T00:00:00.000Z', 1)",
            rusqlite::params![digest, BLOB_MARKER.len() as i64],
        )
        .unwrap();
    }
    let store = fx.open();
    append_with_blob(&store, project_event("A", "x"), &digest);
    assert_eq!(blob_ref_count(&fx, &digest), Some(2));
    assert_eq!(store.shred_project("A").unwrap().blobs_deleted, 0);
    assert!(matches!(
        store.get_blob(&digest).unwrap(),
        BlobLookup::Present(_)
    ));
    assert_eq!(blob_ref_count(&fx, &digest), Some(1));
}

#[test]
fn an_event_names_at_most_one_project() {
    let fx = Fixture::new();
    let store = fx.open();
    let refused = |e: tamma_core::NewEvent| {
        let err = store.append(AppendRequest::events(vec![e])).unwrap_err();
        assert!(matches!(err, StoreError::Invalid(_)), "{err}");
    };
    // A tag for one project and a payload for another.
    refused(ev(
        "PROJECT.CREATE.COMPLETED",
        json!({"project_id": "B", "name": "x"}),
        &[("projectId", "A")],
    ));
    refused(ev(
        "WORKFLOW.START.COMPLETED",
        json!({"workflow_id": "w", "projectId": "B"}),
        &[("project", "A")],
    ));
    // Two project tags, under the same or different keys.
    refused(ev(
        "LOG.WRITE.COMPLETED",
        json!({}),
        &[("projectId", "A"), ("projectId", "B")],
    ));
    refused(ev(
        "LOG.WRITE.COMPLETED",
        json!({}),
        &[("projectId", "A"), ("project_id", "B")],
    ));
    // Two payload fields that disagree.
    refused(ev(
        "LOG.WRITE.COMPLETED",
        json!({"project_id": "A", "projectId": "B"}),
        &[],
    ));
    // The same project named everywhere is one project.
    append_one(
        &store,
        ev(
            "PROJECT.CREATE.COMPLETED",
            json!({"project_id": "A", "projectId": "A"}),
            &[("projectId", "A"), ("project", "A")],
        ),
    );
    store.shred_project("A").unwrap();
    assert!(store
        .snapshot()
        .unwrap()
        .tables
        .iter()
        .all(|t| t.rows.is_empty()));
}

#[test]
fn an_erase_counts_only_what_it_made_unreadable() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(&store, project_event("A", "one"));
    append_one(&store, project_event("A", "two"));
    let first = store.shred_project("A").unwrap();
    assert!(first.key_destroyed);
    assert_eq!(first.events_erased, 2);

    // Erasing it again finds nothing left to erase.
    let again = store.shred_project("A").unwrap();
    assert!(!again.key_destroyed);
    assert_eq!(again.events_erased, 0);
    assert_eq!(again.legacy_events_masked, 0);

    // Used again, then erased again: only the new event counts.
    append_one(&store, project_event("A", "three"));
    let third = store.shred_project("A").unwrap();
    assert!(third.key_destroyed);
    assert_eq!(third.events_erased, 1);
}

#[test]
fn a_cursor_from_before_an_erase_gets_a_snapshot() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(&store, project_event("A", ALPHA_MARKER));
    append_one(&store, project_event("B", BRAVO_MARKER));
    let cursor = store.head().unwrap();
    let filter = EventFilter::tagged("projectId", "B").unwrap();
    store.shred_project("A").unwrap();
    match store.sync(&filter, cursor).unwrap() {
        SyncResponse::Snapshot {
            reason, snapshot, ..
        } => {
            assert_eq!(reason, SnapshotReason::ScopeShredded);
            assert!(!serde_json::to_string(&snapshot)
                .unwrap()
                .contains(ALPHA_MARKER));
        }
        other => panic!("expected a snapshot, got {other:?}"),
    }
    // From the erase on, deltas again.
    let head = store.head().unwrap();
    append_one(&store, project_event("B", "later"));
    assert!(matches!(
        store.sync(&filter, head).unwrap(),
        SyncResponse::Delta { ref events, .. } if events.len() == 1
    ));
}

#[test]
fn readers_racing_an_erase_never_see_its_plaintext_afterwards() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let fx = Fixture::new();
    let store = fx.open();
    append_one(&store, project_event("keep", BRAVO_MARKER));
    for round in 0..12 {
        let project = format!("p{round}");
        for _ in 0..8 {
            append_one(&store, workflow_event(&project, &project, ALPHA_MARKER));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let (store, stop) = (store.clone(), stop.clone());
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let _ = all_events(&store);
                        let _ = store.state_at(store.head().unwrap()).unwrap();
                    }
                })
            })
            .collect();
        store.shred_project(&project).unwrap();
        // Every read that starts after the erase returned sees only tombstones, even while
        // readers that raced it keep going.
        for _ in 0..20 {
            for e in all_events(&store)
                .iter()
                .filter(|e| e.tag("projectId") == Some(project.as_str()))
            {
                assert_eq!(e.payload[ERASED_FIELD], true, "round {round}");
            }
        }
        stop.store(true, Ordering::Relaxed);
        for r in readers {
            r.join().unwrap();
        }
        let (snapshot, _) = store.state_at(store.head().unwrap()).unwrap();
        assert!(!serde_json::to_string(&snapshot)
            .unwrap()
            .contains(ALPHA_MARKER));
    }
    assert_eq!(all_events(&store)[0].payload["name"], BRAVO_MARKER);
}

#[test]
fn a_blob_from_before_sealing_survives_erasing_every_scope_of_a_shared_append() {
    let fx = Fixture::new();
    let before_sealing = migrations::MIGRATIONS
        .iter()
        .position(|(name, _)| *name == "0006_shred_keys")
        .unwrap();
    let digest = tamma_store::blob::BlobFiles::new(fx.blobs())
        .unwrap()
        .write(BLOB_MARKER)
        .unwrap()
        .0;
    {
        let mut conn = Connection::open(fx.db()).unwrap();
        migrations::migrate_to(&mut conn, before_sealing).unwrap();
        conn.execute(
            "INSERT INTO blobs (digest, size, retention_class, ref_count, created_at, last_access)
             VALUES (?1, ?2, 'required', 1, '2026-01-01T00:00:00.000Z', 1)",
            rusqlite::params![digest, BLOB_MARKER.len() as i64],
        )
        .unwrap();
    }
    let store = fx.open();
    // One append, two projects: each owns a reference, so the blob holds three.
    store
        .append(AppendRequest {
            command: None,
            boundary: None,
            events: vec![project_event("A", "x"), project_event("B", "y")],
            blob_refs: vec![digest.clone()],
        })
        .unwrap();
    assert_eq!(blob_ref_count(&fx, &digest), Some(3));

    assert_eq!(store.shred_project("A").unwrap().blobs_deleted, 0);
    assert_eq!(blob_ref_count(&fx, &digest), Some(2));
    assert_eq!(store.shred_project("B").unwrap().blobs_deleted, 0);
    // Only the reference from before sealing is left, and the file with it.
    assert_eq!(blob_ref_count(&fx, &digest), Some(1));
    assert!(matches!(
        store.get_blob(&digest).unwrap(),
        BlobLookup::Present(_)
    ));
}

#[test]
fn a_shared_append_keeps_the_count_exact_until_its_last_scope_is_erased() {
    let fx = Fixture::new();
    let store = fx.open();
    let blob = store.put_blob(BLOB_MARKER, Retention::Required).unwrap();
    store
        .append(AppendRequest {
            command: None,
            boundary: None,
            events: vec![project_event("A", "x"), project_event("B", "y")],
            blob_refs: vec![blob.digest.clone()],
        })
        .unwrap();
    assert_eq!(blob_ref_count(&fx, &blob.digest), Some(2));
    store.shred_project("A").unwrap();
    // B still owns its reference.
    assert_eq!(blob_ref_count(&fx, &blob.digest), Some(1));
    assert_eq!(store.shred_project("B").unwrap().blobs_deleted, 1);
    assert_eq!(store.get_blob(&blob.digest).unwrap(), BlobLookup::Missing);
}
