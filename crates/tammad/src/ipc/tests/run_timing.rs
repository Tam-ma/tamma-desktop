use serde_json::json;
use tamma_core::NewEvent;
use tamma_store::{AppendRequest, StoreConfig};

use super::*;

const WF: &str = "wf-01a24a21-66d7-713c-b818-c0ff037b3d4d";
const GRIDCALC: &str = include_str!("../../run_timing/fixtures/gridcalc-sort.events.json");
const ROOMBOOK: &str = include_str!("../../run_timing/fixtures/roombook-move.events.json");
const GRIDCALC_46: &str = include_str!("../../run_timing/fixtures/gridcalc-sort-v0146.events.json");

/// A store holding the gridcalc-sort fixture's events (the store stamps its own times), with
/// another run's start after it.
fn store_with_fixture(dir: &std::path::Path) -> Store {
    store_with(dir, GRIDCALC, Vec::new())
}

/// A store holding a fixture's events, `noise` events interleaved after every tenth, and
/// another run's start after them.
fn store_with(dir: &std::path::Path, fixture: &str, noise: Vec<NewEvent>) -> Store {
    let store = Store::open_at(
        &dir.join("t.db"),
        &dir.join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    let fixture: Vec<StoredEvent> = serde_json::from_str(fixture).unwrap();
    let mut noise = noise.into_iter();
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
        .collect::<Vec<_>>()
        .chunks(10)
        .flat_map(|c| {
            let mut c = c.to_vec();
            c.extend(noise.next());
            c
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

/// Another project's chat turn, tool call and approval, inside the run's time.
fn other_project() -> Vec<NewEvent> {
    let ev = |ty: &str, payload: Value, tags: &[(&str, &str)]| {
        let mut n = NewEvent::new(EventType::parse(ty).unwrap(), payload);
        for (k, v) in tags {
            n = n.with_tag(k, v).unwrap();
        }
        n
    };
    // Ending now: inside the run's time as the store stamps it.
    let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1000;
    let mut out = Vec::new();
    for i in 0..20 {
        out.push(ev(
            "COST.TURN.RECORDED",
            json!({"agent_id": "orc-otherproject", "turn_id": format!("x{i}"),
                   "at_ms": now + i * 10, "duration_ms": 500}),
            &[("projectId", "otherproject")],
        ));
        out.push(ev(
            "DECISION.AUDIT.MADE",
            json!({"runId": "wf-another", "decisionKind": "tool_approval", "actionId": "shell.run",
                   "escalate": true}),
            &[("projectId", "otherproject"), ("workflowId", "wf-another")],
        ));
    }
    out
}

#[test]
fn the_read_keeps_to_the_run_s_project_and_matches_a_read_of_everything() {
    for (fixture, wf) in [
        (GRIDCALC, WF),
        (ROOMBOOK, "wf-01a24a5a-0632-710e-8f41-5c2ed388f210"),
        // Started by a card's click: the request is found through the card's proposal id.
        (GRIDCALC_46, "wf-01a24adf-4f3e-7385-b4c8-9d0ec9a2b7c6"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with(dir.path(), fixture, other_project());
        // A turn still running when the run ended, recorded after the end.
        let now = time::OffsetDateTime::now_utc().unix_timestamp() * 1000;
        let late = NewEvent::new(
            EventType::parse("COST.TURN.RECORDED").unwrap(),
            json!({"agent_id": wf, "turn_id": "late", "at_ms": now, "duration_ms": 60_000,
                   "role": "implementer", "model": "m", "model_source": "reported"}),
        )
        .with_tag("projectId", "default")
        .unwrap();
        store.append(AppendRequest::events(vec![late])).unwrap();
        let v = call(&store, wf).unwrap();
        // The model over every stored event gives the same turns, waits and buckets.
        let mut every = Vec::new();
        let mut after = Seq::ZERO;
        loop {
            let page = store.read_page(&EventQuery::after(after)).unwrap();
            every.extend(page.events);
            if !page.has_more {
                break;
            }
            after = page.next_after_seq;
        }
        let full = serde_json::to_value(build(wf, &every).unwrap()).unwrap();
        for key in [
            "started_at_ms",
            "buckets",
            "person",
            "turns",
            "delays",
            "answers",
            "phases",
        ] {
            assert_eq!(v[key], full[key], "{wf} {key}");
        }
        assert_eq!(v["start_source"], "request_message", "{wf}");
        let turns = v["turns"].as_array().unwrap();
        assert!(turns.iter().any(|t| t["turn_id"] == "late"), "{wf}");
        assert!(!turns
            .iter()
            .any(|t| t["turn_id"].as_str().unwrap().starts_with('x')));
    }
}

#[test]
fn a_card_whose_message_is_not_stored_is_read_from_before_the_run() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with(dir.path(), "[]", Vec::new());
    let ev = |ty: &str, payload: serde_json::Value, tags: &[(&str, &str)]| {
        let mut n = NewEvent::new(EventType::parse(ty).unwrap(), payload);
        for (k, v) in tags {
            n = n.with_tag(k, v).unwrap();
        }
        n
    };
    let wf = "wf-01a24adf-0000-7000-8000-000000000001";
    let run = &[("workflowId", wf), ("projectId", "default")];
    let events = vec![
        ev(
            "ORC.TOOL.APPROVAL_REQUIRED",
            json!({"messageId": "gone", "proposalId": "p-1", "flowKind": "issue"}),
            &[("orcId", "orc-1"), ("projectId", "default")],
        ),
        ev("WORKFLOW.RUN.STARTED", json!({"workflow_id": wf}), run),
        ev(
            "ORC.TOOL.COMPLETED",
            json!({"tool": "workflow.start", "workflowId": wf, "proposalId": "p-1"}),
            &[("projectId", "default")],
        ),
        ev(
            "WORKFLOW.RUN.COMPLETED",
            json!({"workflow_id": wf, "status": "completed"}),
            run,
        ),
    ];
    store.append(AppendRequest::events(events)).unwrap();
    let v = call(&store, wf).unwrap();
    assert_eq!(v["start_source"], "start_card");
    let cards: Vec<&serde_json::Value> = v["delays"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|d| d["kind"] == "card")
        .collect();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["cause"], "start: issue");
}

#[test]
fn remote_devices_cannot_ask_for_a_run_s_timing() {
    assert!(tamma_saqr::allowlist::check_live(METHOD).is_err());
    assert!(tamma_saqr::allowlist::check_offline(METHOD).is_err());
}

/// Act events carry only their thread's tag: the read finds a turn's session start by the
/// turn's thread, and the turn names the CLI it recorded.
#[test]
fn the_read_finds_a_turn_s_session_start_by_its_thread() {
    let dir = tempfile::tempdir().unwrap();
    let turn = "01a24a4f-7631-70ce-ba70-6b337cf505a9";
    let start = NewEvent::new(
        EventType::parse("ACT.SESSION.STARTED").unwrap(),
        json!({"turnId": turn, "harnessSessionId": "s-1",
               "cli": {"kind": "program", "name": "claude", "version": "2.1.337",
                       "path": "~/.local/bin/claude"}}),
    )
    .with_tag("threadId", WF)
    .unwrap();
    // Stored next to the turn's record (noise goes after every tenth stored event), padded
    // with another run's events.
    let stored: Vec<StoredEvent> = serde_json::from_str(GRIDCALC).unwrap();
    let at = stored
        .iter()
        .filter(|e| !e.event_type.as_str().starts_with("DOCUMENT."))
        .position(|e| e.payload.get("turn_id").and_then(Value::as_str) == Some(turn))
        .unwrap();
    let pad = NewEvent::new(
        EventType::parse("WORKFLOW.RUN.STARTED").unwrap(),
        json!({"workflow_id": "wf-pad"}),
    )
    .with_tag("workflowId", "wf-pad")
    .unwrap();
    let mut noise = vec![pad; at / 10];
    noise.push(start);
    let store = store_with(dir.path(), GRIDCALC, noise);
    let v = call(&store, WF).unwrap();
    let turns = v["turns"].as_array().unwrap();
    let ran = turns.iter().find(|t| t["turn_id"] == turn).unwrap();
    assert_eq!(
        ran["cli"],
        json!({"kind": "program", "name": "claude", "version": "2.1.337",
               "path": "~/.local/bin/claude"})
    );
    // The run's other turns have none on record.
    assert!(turns
        .iter()
        .filter(|t| t["turn_id"] != turn)
        .all(|t| t["cli"].is_null()));
}

/// A turn record naming no thread is skipped, never a failed read.
#[test]
fn a_record_with_an_empty_thread_id_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with_fixture(dir.path());
    let mut events: Vec<StoredEvent> = serde_json::from_str(GRIDCALC).unwrap();
    let seed = events[0].seq;
    events[0].payload = json!({"agent_id": "", "sub_thread_id": "x".repeat(4096)});
    assert!(acts_of_threads(&store, WF, seed, &events)
        .unwrap()
        .is_empty());
}

/// One stored event of `ty` with `payload` and one `key = value` tag.
fn new_event(ty: &str, payload: Value, tag: (&str, &str)) -> NewEvent {
    NewEvent::new(EventType::parse(ty).unwrap(), payload)
        .with_tag(tag.0, tag.1)
        .unwrap()
}

/// A store holding `events` in order, and those events as stored.
fn stored(dir: &std::path::Path, events: Vec<NewEvent>) -> (Store, Vec<StoredEvent>) {
    let store = Store::open_at(
        &dir.join("t.db"),
        &dir.join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    store.append(AppendRequest::events(events)).unwrap();
    let all = read_all(&store, &EventFilter::default(), Seq::ZERO, None).unwrap();
    (store, all)
}

/// The threads looked up are the run's own, from each place a record names one: a turn's
/// `agent_id` and `sub_thread_id`, and a sub-thread's `subThreadId`.
#[test]
fn rev586_the_lookup_reads_each_of_the_run_s_own_threads() {
    let dir = tempfile::tempdir().unwrap();
    let act = |turn: &str, thread: &str| {
        new_event(
            "ACT.SESSION.STARTED",
            json!({"turnId": turn, "harnessSessionId": "s"}),
            ("threadId", thread),
        )
    };
    let (store, all) = stored(
        dir.path(),
        vec![
            new_event(
                "COST.TURN.RECORDED",
                json!({"agent_id": format!("{WF}:completion"), "turn_id": "t1"}),
                ("projectId", "p"),
            ),
            new_event(
                "COST.TURN.RECORDED",
                json!({"agent_id": WF, "sub_thread_id": format!("{WF}:implement"), "turn_id": "t2"}),
                ("projectId", "p"),
            ),
            new_event(
                "SUBTHREAD.SPAWN.RECORDED",
                json!({"subThreadId": format!("{WF}:review")}),
                ("projectId", "p"),
            ),
            act("t1", &format!("{WF}:completion")),
            act("t2", &format!("{WF}:implement")),
            act("t3", &format!("{WF}:review")),
        ],
    );
    let records: Vec<StoredEvent> = all[..3].to_vec();
    let found = acts_of_threads(&store, WF, records[0].seq, &all).unwrap();
    let mut turns: Vec<&str> = found
        .iter()
        .filter_map(|e| e.payload["turnId"].as_str())
        .collect();
    turns.sort_unstable();
    assert_eq!(turns, ["t1", "t2", "t3"]);
    // Each from its own place: without the sub-thread record, its thread isn't read.
    let without: Vec<StoredEvent> = all
        .iter()
        .filter(|e| e.event_type.as_str() != "SUBTHREAD.SPAWN.RECORDED")
        .cloned()
        .collect();
    let found = acts_of_threads(&store, WF, records[0].seq, &without).unwrap();
    assert!(found.iter().all(|e| e.payload["turnId"] != "t3"));
}

/// Another run in the same project names its own threads in the read: they are not looked up.
#[test]
fn rev586_the_lookup_skips_another_run_s_threads() {
    let dir = tempfile::tempdir().unwrap();
    let (store, all) = stored(
        dir.path(),
        vec![
            new_event(
                "COST.TURN.RECORDED",
                json!({"agent_id": "wf-other", "turn_id": "x1"}),
                ("projectId", "p"),
            ),
            new_event(
                "ACT.TOOL.COMPLETED",
                json!({"turnId": "x1", "toolCallId": "c1"}),
                ("threadId", "wf-other"),
            ),
        ],
    );
    let found = acts_of_threads(&store, WF, all[0].seq, &all).unwrap();
    assert!(found.is_empty(), "read another run's act events: {found:?}");
}
