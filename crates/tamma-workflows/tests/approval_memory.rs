//! A project's remembered approval decisions: kept per project and per source, replaced by a
//! newer decision for the same shape, listed for Settings, and removed only by the person.
//! Events carry ids and closed codes, never the shape or the request id.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::json;
use tamma_decide::approval_memory::{
    answer_from_memory_or_route, Answer, MemoryDecision, MemorySource, NewMemory, ShapeKey,
};

fn key(shape: &str) -> ShapeKey {
    ShapeKey {
        key: format!("v1:{}", shape.len()),
        shape: shape.into(),
        action_id: "test.run".into(),
    }
}

fn entry<'a>(key: &'a ShapeKey, decision: MemoryDecision, source: MemorySource) -> NewMemory<'a> {
    NewMemory {
        key,
        decision,
        source,
        decided_by: "local:person",
        source_request_id: Some("req-secret-id"),
    }
}

fn answered(
    wf: &tamma_workflows::Workflows,
    project: &str,
    key: &ShapeKey,
    answerer: MemorySource,
) -> Option<(String, MemoryDecision, MemorySource)> {
    match answer_from_memory_or_route(&wf.approval_memory_for(project), Some(key), answerer, || ())
    {
        Answer::Remembered(r) => Some((r.entry_id, r.decision, r.source)),
        Answer::Routed(()) => None,
    }
}

#[test]
fn a_decision_is_kept_per_project_and_per_source() {
    let h = Harness::new();
    let wf = h.open();
    let npm = key("npm test · tail -n <1 arg>");
    let p1 = wf.approval_memory_for("p1");
    let id = p1
        .remember(&entry(&npm, MemoryDecision::Allow, MemorySource::Person))
        .unwrap();
    assert!(id.starts_with("am-"));
    assert_eq!(
        answered(&wf, "p1", &npm, MemorySource::Person),
        Some((id.clone(), MemoryDecision::Allow, MemorySource::Person))
    );
    // Another project still asks.
    assert_eq!(answered(&wf, "p2", &npm, MemorySource::Person), None);
    // No project: nothing is remembered.
    assert!(!wf.approval_memory_for("").is_attached());

    // The Orchestrator's own decision is stored apart and never answers the person's ask.
    let git = key("git status");
    let orc = p1
        .remember(&entry(
            &git,
            MemoryDecision::Allow,
            MemorySource::Orchestrator,
        ))
        .unwrap();
    assert_eq!(answered(&wf, "p1", &git, MemorySource::Person), None);
    assert_eq!(
        answered(&wf, "p1", &git, MemorySource::Orchestrator),
        Some((
            orc.clone(),
            MemoryDecision::Allow,
            MemorySource::Orchestrator
        ))
    );
    // A person's refusal of the same shape comes first, for the Orchestrator too.
    let person = p1
        .remember(&entry(&git, MemoryDecision::Deny, MemorySource::Person))
        .unwrap();
    assert_ne!(person, orc);
    assert_eq!(
        answered(&wf, "p1", &git, MemorySource::Orchestrator),
        Some((person, MemoryDecision::Deny, MemorySource::Person))
    );
}

#[test]
fn a_newer_decision_replaces_the_older_and_the_same_one_keeps_it() {
    let h = Harness::new();
    let wf = h.open();
    let npm = key("npm test");
    let mem = wf.approval_memory_for("p1");
    let first = mem
        .remember(&entry(&npm, MemoryDecision::Allow, MemorySource::Person))
        .unwrap();
    let again = mem
        .remember(&entry(&npm, MemoryDecision::Allow, MemorySource::Person))
        .unwrap();
    assert_eq!(first, again);
    let refused = mem
        .remember(&entry(&npm, MemoryDecision::Deny, MemorySource::Person))
        .unwrap();
    assert_ne!(first, refused);
    assert_eq!(
        answered(&wf, "p1", &npm, MemorySource::Person).map(|a| a.1),
        Some(MemoryDecision::Deny)
    );
    let listed = wf.governance_memory_list(json!({})).unwrap();
    assert_eq!(listed["entries"].as_array().unwrap().len(), 1);
    // A turn's writes reach the event store with the next outbox flush.
    wf.flush();
    assert_eq!(h.events_of("APPROVAL.MEMORY.REMEMBERED").len(), 2);
    let removed = h.events_of("APPROVAL.MEMORY.REMOVED");
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0]["entry_id"], first);
    assert_eq!(removed[0]["reason"], "replaced");
}

#[test]
fn settings_lists_every_entry_and_the_person_removes_one() {
    let h = Harness::new();
    let wf = h.open();
    let npm = key("npm test · tail -n <1 arg>");
    let git = key("git status");
    let a = wf
        .approval_memory_for("p1")
        .remember(&entry(&npm, MemoryDecision::Allow, MemorySource::Person))
        .unwrap();
    wf.approval_memory_for("p2")
        .remember(&entry(
            &git,
            MemoryDecision::Allow,
            MemorySource::Orchestrator,
        ))
        .unwrap();

    let all = wf.governance_memory_list(json!({})).unwrap();
    let rows = all["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let p1 = rows.iter().find(|r| r["project_id"] == "p1").unwrap();
    assert_eq!(p1["entry_id"], a);
    assert_eq!(p1["shape"], "npm test · tail -n <1 arg>");
    assert_eq!(p1["decision"], "allow");
    assert_eq!(p1["source"], "person");
    assert_eq!(p1["decided_by"], "local:person");
    assert_eq!(p1["source_request_id"], "req-secret-id");
    assert_eq!(p1["action_id"], "test.run");
    assert!(p1["decided_at"].as_str().is_some_and(|s| !s.is_empty()));
    let p2 = rows.iter().find(|r| r["project_id"] == "p2").unwrap();
    assert_eq!(p2["source"], "orchestrator");
    let only = wf
        .governance_memory_list(json!({"project_id": "p2"}))
        .unwrap();
    assert_eq!(only["entries"].as_array().unwrap().len(), 1);
    assert!(wf.governance_memory_list(json!({"project_id": 7})).is_err());

    // Removing restores asking, and is recorded.
    wf.governance_memory_remove(json!({"entry_id": a}), "local:person")
        .unwrap();
    assert_eq!(answered(&wf, "p1", &npm, MemorySource::Person), None);
    let removed = h.events_of("APPROVAL.MEMORY.REMOVED");
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0]["entry_id"], a);
    assert_eq!(removed[0]["project_id"], "p1");
    assert_eq!(removed[0]["reason"], "removed");
    assert!(wf
        .governance_memory_remove(json!({"entry_id": a}), "local:person")
        .is_err());
    assert!(wf
        .governance_memory_remove(json!({"entry_id": "ah-1"}), "local:person")
        .is_err());
    assert_eq!(
        wf.governance_memory_list(json!({})).unwrap()["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // No event names the shape or the request it answered.
    for ty in ["APPROVAL.MEMORY.REMEMBERED", "APPROVAL.MEMORY.REMOVED"] {
        for payload in h.events_of(ty) {
            let text = payload.to_string();
            for needle in ["npm", "git status", "req-secret-id", "tail"] {
                assert!(!text.contains(needle), "{ty} names {needle}: {text}");
            }
        }
    }
}
