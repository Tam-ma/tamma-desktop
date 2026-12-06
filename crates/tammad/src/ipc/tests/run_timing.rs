use serde_json::json;
use tamma_core::NewEvent;
use tamma_store::{AppendRequest, StoreConfig};

use super::*;

const WF: &str = "wf-01a24a21-66d7-713c-b818-c0ff037b3d4d";

/// A store holding the gridcalc-sort fixture's events (the store stamps its own times), with
/// another run's start after it.
fn store_with_fixture(dir: &std::path::Path) -> Store {
    let store = Store::open_at(
        &dir.join("t.db"),
        &dir.join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    let fixture: Vec<StoredEvent> = serde_json::from_str(include_str!(
        "../../run_timing/fixtures/gridcalc-sort.events.json"
    ))
    .unwrap();
    let mut events: Vec<NewEvent> = fixture
        .into_iter()
        // The store checks document events' full payloads, which the trimmed fixture leaves
        // out; the model only uses them as markers of Tamma's own steps.
        .filter(|e| !e.event_type.as_str().starts_with("DOCUMENT."))
        .map(|e| {
            let mut n = NewEvent::new(e.event_type, e.payload);
            n.tags = e.tags;
            n
        })
        .collect();
    events.push(
        NewEvent::new(
            EventType::parse("WORKFLOW.RUN.STARTED").unwrap(),
            json!({"workflow_id": "wf-other"}),
        )
        .with_tag("workflowId", "wf-other")
        .unwrap(),
    );
    for chunk in events.chunks(64) {
        store.append(AppendRequest::events(chunk.to_vec())).unwrap();
    }
    store
}

#[test]
fn the_read_finds_the_run_s_untagged_turns_audits_and_request() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with_fixture(dir.path());
    let v = call(&store, WF).unwrap();
    assert_eq!(v["workflow_id"], WF);
    assert_eq!(v["status"], "completed");
    // The request message comes before the run's first event and carries no run tag.
    assert_eq!(v["start_source"], "request_message");
    // Turn records carry the run in their payload only.
    let turns = v["turns"].as_array().unwrap();
    let run_turns = turns
        .iter()
        .filter(|t| t["agent"] != "orchestrator")
        .count();
    assert_eq!(run_turns, 24);
    // Audits carry it in their payload only too.
    assert_eq!(v["person"]["tool_approvals"], 13);
    assert_eq!(v["person"]["cards"], 5);
    let b = &v["buckets"];
    let total: i64 = [
        "agent_ms",
        "tools_ms",
        "person_ms",
        "repair_ms",
        "tamma_ms",
        "unexplained_ms",
    ]
    .iter()
    .map(|k| b[k].as_i64().unwrap())
    .sum();
    assert_eq!(total, v["wall_ms"].as_i64().unwrap());
}

#[test]
fn an_unknown_run_is_not_found_and_a_bad_id_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with_fixture(dir.path());
    let missing = call(&store, "wf-missing").unwrap_err();
    assert_eq!(missing.kind(), Some(ErrorCode::NotFound));
    let empty = call(&store, " ").unwrap_err();
    assert_eq!(empty.kind(), Some(ErrorCode::InvalidParams));
    let long = call(&store, &"w".repeat(MAX_ID_CHARS + 1)).unwrap_err();
    assert_eq!(long.kind(), Some(ErrorCode::InvalidParams));
}
