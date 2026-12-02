//! The automation tutorial gate (owner decision 19): nothing runs by itself until the tutorial
//! is finished, finishing it is recorded with its version, and a newer required version turns
//! automation off again until the update is done.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::governance::shipped_catalog;
use tamma_workflows::tutorial::{self, TutorialRecord, STATEMENTS, TUTORIAL_VERSION};

fn ticks() -> Value {
    Value::Array(
        STATEMENTS
            .iter()
            .map(|(screen, statement)| {
                json!({"screen": screen, "statement": statement, "at": "2026-11-28T00:01:00.000Z"})
            })
            .collect(),
    )
}

fn complete(level: u8) -> Value {
    json!({"version": TUTORIAL_VERSION, "level": level, "ticks": ticks()})
}

/// An action the shipped catalog runs by itself at 75 (whatever the catalog's levels are).
fn runs_at_75() -> String {
    shipped_catalog()
        .descriptors
        .iter()
        .find(|d| d.escalatable && (1..=75).contains(&d.shipped_min_autonomy))
        .expect("some action runs at 75")
        .key
        .clone()
}

fn decision(wf: &tamma_workflows::Workflows, key: &str) -> String {
    wf.governance_policy_check(json!({"action_key": key}))
        .unwrap()["decision"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn nothing_runs_by_itself_until_the_tutorial_is_finished() {
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    // An existing user's stored level is kept, but every decision is made at 0.
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let dial = wf.governance_dial_get().unwrap();
    assert_eq!(dial["value"], 100);
    assert_eq!(dial["effective_value"], 0);
    assert_eq!(dial["automation_paused_for_tutorial"], true);
    for desc in &shipped_catalog().descriptors {
        assert_ne!(
            decision(&wf, &desc.key),
            "automated",
            "{} ran by itself before the tutorial",
            desc.key
        );
    }
    // Actions that can wait for a person wait (pause), rather than failing.
    assert_eq!(decision(&wf, &runs_at_75()), "human");
    let status = wf.governance_tutorial_status().unwrap();
    assert_eq!(status["completed"], false);
    assert_eq!(status["automation_paused"], true);
    assert_eq!(status["needs_update"], false);
}

#[test]
fn stored_per_action_levels_cannot_get_around_the_gate() {
    let stored = tamma_workflows::governance::AutonomyPolicy {
        global_dial: 100,
        action_assignments: serde_json::from_value(
            json!([{"actionKey": "effect:forge.pr.create", "minAutonomy": 0}]),
        )
        .unwrap(),
        ..Default::default()
    };
    let resolve = |p: &tamma_workflows::governance::AutonomyPolicy, key: &str| {
        tamma_workflows::governance::resolve_threshold(shipped_catalog(), p, key, p.global_dial)
    };
    assert!(resolve(&stored, "effect:forge.pr.create").automated);
    let gated = tamma_workflows::policy::tutorial_gated(stored);
    assert_eq!(gated.global_dial, 0);
    for desc in &shipped_catalog().descriptors {
        assert!(!resolve(&gated, &desc.key).automated, "{}", desc.key);
    }
}

#[test]
fn finishing_records_the_version_ticks_and_level_and_turns_automation_on() {
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    let done = wf
        .governance_tutorial_complete(complete(75), "local-uid:501")
        .unwrap();
    assert_eq!(done["value"], 75);
    let status = wf.governance_tutorial_status().unwrap();
    assert_eq!(status["completed"], true);
    assert_eq!(status["completed_version"], TUTORIAL_VERSION);
    assert_eq!(status["level"], 75);
    assert_eq!(status["automation_paused"], false);
    assert_eq!(status["saved_to"], "this_computer");
    assert!(status["completed_at"].as_str().is_some());

    let dial = wf.governance_dial_get().unwrap();
    assert_eq!(dial["value"], 75);
    assert_eq!(dial["effective_value"], 75);
    // At 75, an action at or below 75 now runs; merging to the main branch (95) still asks.
    assert_eq!(decision(&wf, &runs_at_75()), "automated");
    assert_eq!(decision(&wf, "effect:forge.pr.merge"), "human");

    let ev = h.events_of("POLICY.TUTORIAL.COMPLETED");
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["version"], TUTORIAL_VERSION);
    assert_eq!(ev[0]["level"], 75);
    let changed = h.events_of("POLICY.AUTONOMY.CHANGED");
    assert_eq!(changed.last().unwrap()["surface"], "tutorial");

    // Survives a restart.
    drop(wf);
    let wf = h.open_before_tutorial();
    assert_eq!(wf.governance_tutorial_status().unwrap()["completed"], true);
}

#[test]
fn the_chosen_level_is_the_one_turned_on() {
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    wf.governance_tutorial_complete(complete(50), "local-uid:501")
        .unwrap();
    assert_eq!(wf.governance_dial_get().unwrap()["value"], 50);
    assert_eq!(decision(&wf, "effect:forge.pr.merge"), "human");
}

#[test]
fn every_tick_and_the_current_version_are_required() {
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    let refused = |body: Value| {
        let err = wf
            .governance_tutorial_complete(body, "local-uid:501")
            .unwrap_err();
        err.data.unwrap()["code"].as_str().unwrap().to_owned()
    };
    // A tick missing.
    let mut two = ticks();
    two.as_array_mut().unwrap().pop();
    assert_eq!(
        refused(json!({"version": TUTORIAL_VERSION, "level": 75, "ticks": two})),
        "TUTORIAL.TICKS"
    );
    // The same tick twice instead of each once.
    let mut twice = ticks();
    let first = twice[0].clone();
    twice.as_array_mut().unwrap()[1] = first;
    assert_eq!(
        refused(json!({"version": TUTORIAL_VERSION, "level": 75, "ticks": twice})),
        "TUTORIAL.TICKS"
    );
    // Old wording.
    let mut old = ticks();
    old[1]["statement"] = json!("default-75/0");
    assert_eq!(
        refused(json!({"version": TUTORIAL_VERSION, "level": 75, "ticks": old})),
        "TUTORIAL.TICKS"
    );
    // Another version.
    assert_eq!(
        refused(json!({"version": TUTORIAL_VERSION + 1, "level": 75, "ticks": ticks()})),
        "TUTORIAL.VERSION"
    );
    // Out-of-range level.
    assert_eq!(
        refused(json!({"version": TUTORIAL_VERSION, "level": 101, "ticks": ticks()})),
        "POLICY.DIAL.OUT_OF_RANGE"
    );
    assert_eq!(wf.governance_tutorial_status().unwrap()["completed"], false);
    assert!(h.events_of("POLICY.TUTORIAL.COMPLETED").is_empty());
}

#[test]
fn an_older_required_version_turns_automation_off_until_the_update() {
    let old = TutorialRecord {
        version: tutorial::TUTORIAL_REQUIRED_VERSION - 1,
        level: 75,
        ticks: vec![],
        completed_at: "2026-11-01T00:00:00.000Z".into(),
        completed_by: "local-uid:501".into(),
        synced_to_account: false,
    };
    assert!(!tutorial::satisfies(Some(&old)));
    let status = tutorial::status_json(Some(&old));
    assert_eq!(status["completed"], false);
    assert_eq!(status["needs_update"], true);
    assert_eq!(status["automation_paused"], true);

    // Stored on disk, the old record gates decisions just like no record.
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    wf.governance_tutorial_complete(complete(100), "local-uid:501")
        .unwrap();
    assert_eq!(decision(&wf, "effect:forge.pr.create"), "automated");
    let conn = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    conn.execute(
        "UPDATE meta SET value = ?2 WHERE key = ?1",
        rusqlite::params![tutorial::META_KEY, serde_json::to_string(&old).unwrap()],
    )
    .unwrap();
    assert_eq!(decision(&wf, "effect:forge.pr.create"), "human");
    assert_eq!(
        wf.governance_tutorial_status().unwrap()["needs_update"],
        true
    );
}

#[test]
fn scheduled_work_waits_instead_of_being_dropped() {
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    wf.schedule_create(
        json!({"schedule_id": "plan-q", "definition_id": "adl.plan", "trigger": {"kind": "git", "ref": "refs/heads/main"}}),
        "local:test",
    )
    .unwrap();
    let fired = wf
        .schedule_trigger(json!({"schedule_id": "plan-q", "source_key": "refs/heads/main@aaaa"}))
        .unwrap();
    assert_eq!(fired["state"], "queued", "{fired}");
    assert_eq!(fired["reason"], "tutorial");
    // The tick leaves it waiting while the tutorial is unfinished.
    let tick = wf.schedule_tick().unwrap();
    assert!(tick["fired"].as_array().unwrap().is_empty(), "{tick}");
    assert!(h.events_of("SCHEDULE.OCCURRENCE.DENIED").is_empty());
    assert_eq!(h.events_of("SCHEDULE.OCCURRENCE.QUEUED").len(), 1);

    wf.governance_tutorial_complete(complete(100), "local-uid:501")
        .unwrap();
    let tick = wf.schedule_tick().unwrap();
    assert_eq!(
        tick["fired"][0]["occurrence_id"], fired["occurrence_id"],
        "{tick}"
    );
    assert_eq!(tick["fired"][0]["state"], "dispatched", "{tick}");
}
