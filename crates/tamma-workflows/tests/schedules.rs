//! D4-6 at-most-once schedule ledger.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::Harness;
use serde_json::{json, Value};

const MIN: i64 = 60_000;

fn states(wf: &tamma_workflows::Workflows, id: &str) -> Vec<String> {
    let h = wf
        .schedule_history(json!({"schedule_id": id, "limit": 500}))
        .unwrap();
    let mut v: Vec<String> = h["occurrences"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["state"].as_str().unwrap().to_owned())
        .collect();
    v.reverse();
    v
}

fn drive_fired(wf: &tamma_workflows::Workflows, tick: &Value) {
    for f in tick["fired"].as_array().unwrap() {
        if let Some(id) = f["workflow_id"].as_str() {
            wf.drive(id).unwrap();
        }
    }
}

#[test]
fn cron_occurrences_are_at_most_once_with_visible_misses() {
    let h = Harness::new();
    let wf = h.open();
    let s = wf
        .schedule_create(json!({"schedule_id": "nightly-triage", "project_id": "proj", "definition_id": "adl.triage", "trigger": {"kind": "cron", "expr": "*/5 * * * *"}, "input": {"brief": "Triage new issues."}, "command_id": "create-1"}), "local:test")
        .unwrap();
    assert_eq!(s["schedule"]["enabled"], true);
    let replay = wf.schedule_create(json!({"schedule_id": "nightly-triage", "project_id": "proj", "definition_id": "adl.triage", "trigger": {"kind": "cron", "expr": "*/5 * * * *"}, "input": {"brief": "Triage new issues."}, "command_id": "create-1"}), "local:test").unwrap();
    assert_eq!(replay, s, "create replays its receipt");

    h.clock.advance(5 * MIN);
    let t = wf.schedule_tick().unwrap();
    assert_eq!(t["fired"].as_array().unwrap().len(), 1);
    drive_fired(&wf, &t);
    assert_eq!(
        wf.schedule_tick().unwrap()["fired"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "a second tick never re-runs"
    );

    // Daemon down for an hour: older slots are missed (visible), run_latest runs the newest once.
    h.clock.advance(60 * MIN);
    let t = wf.schedule_tick().unwrap();
    assert_eq!(t["fired"].as_array().unwrap().len(), 1);
    drive_fired(&wf, &t);
    let st = states(&wf, "nightly-triage");
    assert_eq!(st.iter().filter(|s| *s == "missed").count(), 11, "{st:?}");
    // Nothing verifies a triage here, so each dispatched run ends as not done.
    assert_eq!(
        st.iter().filter(|s| *s == "not_done").count(),
        2,
        "dispatched runs end, as not done until verified: {st:?}"
    );
    let list = wf.schedule_list(json!({})).unwrap();
    assert_eq!(list["schedules"][0]["attention"], 11);
    assert!(list["schedules"][0]["next_run"].is_string());

    // Pause stops triggers (no backfill on resume) but run-now still works.
    wf.schedule_pause(
        json!({"schedule_id": "nightly-triage", "command_id": "pause-1"}),
        "local:test",
    )
    .unwrap();
    h.clock.advance(30 * MIN);
    assert_eq!(
        wf.schedule_tick().unwrap()["fired"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let run = wf
        .schedule_run_now(
            json!({"schedule_id": "nightly-triage", "command_id": "run-now-1", "wait": true}),
            "local:test",
        )
        .unwrap();
    assert_eq!(run["state"], "dispatched");
    assert_eq!(
        run["workflow_status"], "escalated",
        "held as not done: {run}"
    );
    let dup = wf
        .schedule_run_now(
            json!({"schedule_id": "nightly-triage", "command_id": "run-now-1"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(
        dup["state"], "duplicate",
        "run-now retries are the same occurrence"
    );
    let resumed = wf
        .schedule_resume(
            json!({"schedule_id": "nightly-triage", "expected_version": 2}),
            "local:test",
        )
        .unwrap();
    assert_eq!(resumed["schedule"]["version"], 3);
    assert_eq!(
        wf.schedule_tick().unwrap()["fired"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "paused window not backfilled"
    );
    let stale = wf
        .schedule_pause(
            json!({"schedule_id": "nightly-triage", "expected_version": 1}),
            "local:test",
        )
        .unwrap_err();
    assert_eq!(stale.stable_code(), Some("SCHEDULE.VERSION.CONFLICT"));
}

#[test]
fn crash_after_claim_is_unknown_not_rerun() {
    let h = Harness::new();
    {
        let wf = h.open();
        wf.schedule_create(json!({"schedule_id": "s1", "definition_id": "adl.triage", "trigger": {"kind": "cron", "expr": "0 * * * *"}}), "local:test").unwrap();
        h.clock.advance(60 * MIN);
        h.faults.arm("schedule.after_claim", 1);
        let err = wf.schedule_tick().unwrap_err();
        assert_eq!(err.stable_code(), Some("FAULT.INJECTED"));
    }
    let wf = h.open();
    let report = wf.recover().unwrap();
    assert_eq!(report["schedule_unknown"], 1);
    assert_eq!(states(&wf, "s1"), ["unknown"]);
    // The same slot is never re-run, even though the cursor did not advance.
    let t = wf.schedule_tick().unwrap();
    assert!(
        t["fired"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["state"] == "duplicate"),
        "{t}"
    );
    assert_eq!(
        wf.workflow_list(json!({})).unwrap()["workflows"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "no workflow started for the unknown claim"
    );
    assert!(h
        .event_types()
        .iter()
        .any(|t| t == "SCHEDULE.OCCURRENCE.UNKNOWN"));
}

#[test]
fn overlap_queue_and_event_triggers() {
    let h = Harness::new();
    let wf = h.open();
    // Dial 40 < doc.accept.plan (45) so adl.plan waits for human plan acceptance and stays active.
    wf.governance_dial_set(json!({"value": 40}), "local:test")
        .unwrap();
    wf.schedule_create(json!({"schedule_id": "plan-q", "definition_id": "adl.plan", "overlap": "queue_one", "trigger": {"kind": "git", "ref": "refs/heads/main"}}), "local:test").unwrap();
    let a = wf
        .schedule_trigger(
            json!({"schedule_id": "plan-q", "source_key": "refs/heads/main@aaaa", "wait": true}),
        )
        .unwrap();
    assert_eq!(a["workflow_status"], "waiting");
    let dup = wf
        .schedule_trigger(json!({"schedule_id": "plan-q", "source_key": "refs/heads/main@aaaa"}))
        .unwrap();
    assert_eq!(dup["state"], "duplicate");
    let b = wf
        .schedule_trigger(json!({"schedule_id": "plan-q", "source_key": "refs/heads/main@bbbb"}))
        .unwrap();
    assert_eq!(b["state"], "queued");
    let c = wf
        .schedule_trigger(json!({"schedule_id": "plan-q", "source_key": "refs/heads/main@cccc"}))
        .unwrap();
    assert_eq!(
        c["state"], "skipped_overlap",
        "queue_one keeps at most one queued"
    );
    // The first run finishes → the queued occurrence dispatches on the next tick.
    wf.workflow_cancel(json!({"workflow_id": a["workflow_id"]}), "local:test")
        .unwrap();
    let t = wf.schedule_tick().unwrap();
    assert_eq!(t["fired"][0]["occurrence_id"], b["occurrence_id"]);
    assert_eq!(t["fired"][0]["state"], "dispatched");

    // Webhooks: dedupe by delivery id and expire stale deliveries.
    wf.schedule_create(json!({"schedule_id": "hook", "definition_id": "adl.triage", "trigger": {"kind": "webhook", "ttl_ms": 60000}}), "local:test").unwrap();
    let now = h.clock_now();
    let old = wf.schedule_trigger(json!({"schedule_id": "hook", "source_key": "delivery-1", "occurred_at_ms": now - 120_000})).unwrap();
    assert_eq!(old["state"], "expired");
    let fresh = wf
        .schedule_trigger(json!({"schedule_id": "hook", "source_key": "delivery-2", "wait": true}))
        .unwrap();
    assert_eq!(
        fresh["workflow_status"], "escalated",
        "held as not done: {fresh}"
    );
    assert_eq!(
        wf.schedule_trigger(json!({"schedule_id": "hook", "source_key": "delivery-2"}))
            .unwrap()["state"],
        "duplicate"
    );

    // Validation: tz database names are a documented limitation, bad cron is rejected.
    let tz = wf.schedule_create(json!({"definition_id": "adl.triage", "trigger": {"kind": "cron", "expr": "0 9 * * *", "tz": "Europe/Paris"}}), "local:test").unwrap_err();
    assert_eq!(tz.stable_code(), Some("SCHEDULE.TZ.UNSUPPORTED"));
    let cron = wf.schedule_create(json!({"definition_id": "adl.triage", "trigger": {"kind": "cron", "expr": "every day"}}), "local:test").unwrap_err();
    assert_eq!(cron.stable_code(), Some("SCHEDULE.CRON.INVALID"));
    let input = wf.schedule_create(json!({"definition_id": "adl.triage", "trigger": {"kind": "git", "ref": "main"}, "input": {"command_id": "x"}}), "local:test").unwrap_err();
    assert!(input.message.contains("not a workflow start field"));
}
