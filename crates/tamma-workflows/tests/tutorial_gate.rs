//! The automation tutorial gate (owner decision 19): nothing runs by itself until the tutorial
//! is finished, finishing it is recorded with its version, and a newer required version turns
//! automation off again until the update is done.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::{pending_task, respond, status, Harness};
use serde_json::{json, Value};
use tamma_workflows::governance::shipped_catalog;
use tamma_workflows::ports::ImplementPhase;
use tamma_workflows::tools::ToolCaller;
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
    // Only level-0 actions run: the plain reads (owner's rule: reads are level 0 and never
    // ask) and Tamma's own bookkeeping listed below.
    let mut reads = Vec::new();
    for desc in &shipped_catalog().descriptors {
        if desc.shipped_min_autonomy == 0 {
            assert_eq!(decision(&wf, &desc.key), "automated", "{}", desc.key);
            reads.push(desc.key.as_str());
            continue;
        }
        assert_ne!(
            decision(&wf, &desc.key),
            "automated",
            "{} ran by itself before the tutorial",
            desc.key
        );
    }
    reads.sort_unstable();
    // The plain reads, and Tamma's own wrappers for the person's added MCP servers, whose
    // tool call is decided on its own as `mcp__<server>__<tool>`. One write is here too:
    // `project.repos.record` is Tamma's own bookkeeping (owner ruling on #947). It writes only
    // Tamma's own rows for one project, never a file or a repository, and every path it keeps
    // is re-checked against the project root, so it never asks, before the tutorial or after.
    // A second: `process.stop.recorded` stops only a process Tamma started and recorded, matched
    // by its id and start time (owner dial on #958: stopping Tamma's own never asks).
    assert_eq!(
        reads,
        [
            "fs.read",
            "git.read",
            "machine.load.read",
            "mcp.server.start",
            "mcp.servers.call",
            "mcp.servers.read",
            "process.stop.recorded",
            "project.processes.list",
            "project.repos.find",
            "project.repos.record",
            "worktree.status"
        ]
    );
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
        // A plain read (level 0) runs at every dial; a stored level never lowers anything
        // else to it.
        assert_eq!(
            resolve(&gated, &desc.key).automated,
            desc.shipped_min_autonomy == 0,
            "{}",
            desc.key
        );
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
        ticks: serde_json::from_value(ticks()).unwrap(),
        completed_at: "2026-11-01T00:00:00.000Z".into(),
        completed_by: "local-uid:501".into(),
        synced_to_account: false,
    };
    assert!(!tutorial::satisfies(Some(&old)));
    let status = tutorial::status_json(Some(&old));
    assert_eq!(status["completed"], false);
    assert_eq!(status["needs_update"], true);
    assert_eq!(status["automation_paused"], true);
    // The short update starts on the level the person had.
    assert_eq!(status["level"], 75);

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

/// Removes the finished-tutorial record, as an upgrade to a version that needs it does.
fn unfinish(h: &Harness) {
    rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite"))
        .unwrap()
        .execute("DELETE FROM meta WHERE key = 'automation_tutorial'", [])
        .unwrap();
}

fn trigger_states(h: &Harness) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT message_id, state FROM orc_messages WHERE channel = 'trigger' ORDER BY seq",
        )
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn recording_waker(wf: &tamma_workflows::Workflows) -> Arc<Mutex<Vec<(String, String)>>> {
    let woken = Arc::new(Mutex::new(Vec::new()));
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |project: String, message: String| {
        sink.lock().unwrap().push((project, message));
    }));
    woken
}

#[test]
fn wake_ups_wait_until_the_tutorial_is_finished_then_run() {
    let h = Harness::new();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let tamma = ToolCaller::Tamma {
        project_id: "proj-a".into(),
        orc_id: "orc-test".into(),
    };
    wf.builtin_tool_call(&tamma, "wake.schedule", json!({"cron": "*/5 * * * *"}))
        .unwrap();
    h.clock.advance(6 * 60_000);
    // No host to wake: the wake-up is recorded and waits.
    assert_eq!(
        wf.watch_tick().unwrap()["fired"].as_array().unwrap().len(),
        1
    );
    drop(wf);

    // The person upgrades to a version whose tutorial they have not done.
    unfinish(&h);
    let wf = h.open_before_tutorial();
    let woken = recording_waker(&wf);
    assert_eq!(wf.recover().unwrap()["wakes_redelivered"], 0);
    assert!(
        woken.lock().unwrap().is_empty(),
        "nothing is woken at restart"
    );
    // A due watcher does not fire.
    h.clock.advance(6 * 60_000);
    let tick = wf.watch_tick().unwrap();
    assert_eq!(tick["fired"], json!([]), "{tick}");
    assert_eq!(tick["held"], "tutorial");
    // Waking the project by hand still holds, and the wake-up keeps waiting.
    let (message_id, state) = trigger_states(&h)[0].clone();
    assert_eq!(state, "recorded");
    let out = wf.orc_wake("proj-a", &message_id).unwrap();
    assert_eq!(out["held"], "tutorial", "{out}");
    assert_eq!(trigger_states(&h)[0].1, "recorded");
    assert!(
        h.chat.calls().is_empty(),
        "no model runs before the tutorial"
    );

    // Finishing the tutorial delivers the waiting wake-up.
    wf.governance_tutorial_complete(complete(100), "local-uid:501")
        .unwrap();
    let delivered = woken.lock().unwrap().clone();
    assert_eq!(delivered, vec![("proj-a".to_owned(), message_id.clone())]);
    let out = wf.orc_wake("proj-a", &message_id).unwrap();
    assert!(out["reply"].as_str().is_some(), "{out}");
    assert_eq!(h.chat.calls().len(), 1);
}

#[test]
fn peer_retries_and_issue_checks_wait_until_the_tutorial_is_finished() {
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    let retry = wf.orc_peer_retry_offline(Value::Null).unwrap();
    assert_eq!(retry["held"], "tutorial", "{retry}");
    assert_eq!(retry["delivered"], 0);
    let intake = wf.intake_tick().unwrap();
    assert_eq!(intake["held"], "tutorial", "{intake}");
    assert_eq!(intake["started"], json!([]));

    wf.governance_tutorial_complete(complete(75), "local-uid:501")
        .unwrap();
    assert!(wf.orc_peer_retry_offline(Value::Null).unwrap()["held"].is_null());
    assert!(wf.intake_tick().unwrap()["held"].is_null());
}

#[test]
fn a_running_workflow_waits_in_needs_you_instead_of_failing() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    wf.governance_dial_set(json!({"value": 90}), "local:test")
        .unwrap();
    h.implementer.on(
        ImplementPhase::Red,
        &[(
            "tests/greeting.rs",
            "#[test] fn greets() { assert_eq!(greet(), \"hi\"); }\n",
        )],
    );
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "src/greeting.rs",
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )],
    );
    h.runner.outcomes(&[false, true]);
    // The background service stops part-way through, after the push is sent.
    h.faults.arm("effect.after_dispatch", 1);
    wf.workflow_start(json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-42", "project_id": "proj", "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"], "title": "Add greeting"}), "local:test")
        .unwrap_err();
    drop(wf);

    // It restarts on a version whose tutorial the person has not finished.
    unfinish(&h);
    let wf = h.open_before_tutorial();
    let report = wf.recover().unwrap();
    let id = report["resumed"][0]["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(report["resumed"][0]["status"], "waiting", "{report}");
    let task = pending_task(&wf, &id);
    assert_eq!(task["kind"], "action", "{task}");
    assert_eq!(task["action_key"], "effect:model.turn.run", "{task}");

    // Approving runs that one step; the next one asks again until the tutorial is finished.
    let r = respond(&wf, &task, "accept", json!({}));
    assert_ne!(r["workflow"]["status"], "failed", "{r}");
    wf.governance_tutorial_complete(complete(90), "local-uid:501")
        .unwrap();
    let mut st = status(&wf, &id);
    for _ in 0..10 {
        if st["status"] != "waiting" {
            break;
        }
        let task = pending_task(&wf, &id);
        if task["action_key"] == "effect:forge.pr.merge" {
            break;
        }
        respond(&wf, &task, "accept", json!({}));
        st = status(&wf, &id);
    }
    assert_eq!(
        pending_task(&wf, &id)["action_key"],
        "effect:forge.pr.merge",
        "{st}"
    );
}

fn put(conn: &rusqlite::Connection, record: &TutorialRecord) {
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('automation_tutorial', ?1)",
        [serde_json::to_string(record).unwrap()],
    )
    .unwrap();
}

#[test]
fn a_record_with_missing_ticks_or_bad_times_does_not_count() {
    let h = Harness::new();
    let wf = h.open_before_tutorial();
    for bad in [
        json!([]),
        json!([{"screen": 2, "statement": STATEMENTS[0].1, "at": "yesterday"}, {"screen": 5, "statement": STATEMENTS[1].1, "at": "2026-11-28T00:01:00Z"}, {"screen": 12, "statement": STATEMENTS[2].1, "at": "2026-11-28T00:01:00Z"}]),
    ] {
        let err = wf
            .governance_tutorial_complete(
                json!({"version": TUTORIAL_VERSION, "level": 75, "ticks": bad}),
                "local-uid:501",
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("tick") || err.to_string().contains("time"),
            "{err}"
        );
    }
    drop(wf);
    // A stored record is checked again when read: a bad time turns automation off.
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut record = TutorialRecord {
        version: TUTORIAL_VERSION,
        level: 75,
        ticks: serde_json::from_value(ticks()).unwrap(),
        completed_at: "2026-11-28T00:02:00Z".into(),
        completed_by: "local-uid:501".into(),
        synced_to_account: false,
    };
    put(&conn, &record);
    assert!(tutorial::automation_allowed(&conn).unwrap());
    record.ticks[1].at = "not a time".into();
    put(&conn, &record);
    assert!(!tutorial::automation_allowed(&conn).unwrap());
    record.ticks[1].at = "2026-11-28T00:01:00Z".into();
    record.ticks.pop();
    put(&conn, &record);
    assert!(!tutorial::automation_allowed(&conn).unwrap());
    // A malformed record is shown as never finished: the full tutorial, not the short update,
    // and none of its values are reused.
    let status = tutorial::status_json(tutorial::record(&conn).unwrap().as_ref());
    assert_eq!(status["completed"], false, "{status}");
    assert_eq!(status["needs_update"], false, "{status}");
    assert!(status["level"].is_null(), "{status}");
    assert!(status["completed_version"].is_null(), "{status}");
    conn.execute(
        "UPDATE meta SET value = '{not json' WHERE key = 'automation_tutorial'",
        [],
    )
    .unwrap();
    assert!(!tutorial::automation_allowed(&conn).unwrap());
}

/// Starts a run before the tutorial is finished and approves every question until the run
/// reaches its done check, which then asks to run. Returns the run and that question.
fn run_to_completion_hold(
    h: &Harness,
    repo: &std::path::Path,
) -> (tamma_workflows::Workflows, String, Value) {
    let wf = h.open_before_tutorial();
    h.implementer.on(
        ImplementPhase::Green,
        &[(
            "src/greeting.rs",
            "pub fn greet() -> &'static str { \"hi\" }\n",
        )],
    );
    h.runner.outcomes(&[false, true]);
    let s = wf.workflow_start(json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-7", "project_id": "proj", "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"], "title": "Add greeting"}), "local:test").unwrap();
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    for _ in 0..80 {
        let task = pending_task(&wf, &id);
        assert!(
            task.is_object(),
            "the run stopped without reaching its done check: {}",
            status(&wf, &id)
        );
        if task["subject"]["id"] == "completion" {
            assert_eq!(task["action_key"], "effect:model.turn.run", "{task}");
            assert_eq!(status(&wf, &id)["status"], "waiting");
            return (wf, id, task);
        }
        respond(&wf, &task, "accept", json!({}));
    }
    panic!("too many questions");
}

#[test]
fn approving_the_done_check_before_the_tutorial_runs_it_and_completes() {
    let (h, repo) = Harness::new().with_git();
    let (wf, id, task) = run_to_completion_hold(&h, &repo);
    let r = respond(&wf, &task, "accept", json!({}));
    common::assert_ended(&common::status(
        &wf,
        r["workflow"]["workflow_id"].as_str().unwrap(),
    ));
    // At most the not-done question remains, never the tutorial's.
    assert!(wf.task_inbox(json!({"workflow_id": id})).unwrap()["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|t| t["subject"]["kind"] == "not_done"));
}

#[test]
fn declining_the_done_check_before_the_tutorial_stops_the_run() {
    let (h, repo) = Harness::new().with_git();
    let (wf, id, task) = run_to_completion_hold(&h, &repo);
    let runs_before = h.runner.calls().len();
    let r = respond(&wf, &task, "reject", json!({}));
    assert_eq!(r["workflow"]["status"], "rejected", "{r}");
    assert_eq!(status(&wf, &id)["status"], "rejected");
    assert_eq!(
        h.runner.calls().len(),
        runs_before,
        "no tests ran after the person said no"
    );
    assert_eq!(h.events_of("WORKFLOW.RUN.REJECTED").len(), 1);
}

#[test]
fn finishing_the_tutorial_lets_a_held_done_check_run_without_a_stale_question() {
    let (h, repo) = Harness::new().with_git();
    let (wf, id, _task) = run_to_completion_hold(&h, &repo);
    wf.governance_tutorial_complete(complete(75), "local-uid:501")
        .unwrap();
    wf.drive(&id).unwrap();
    common::assert_ended(&status(&wf, &id));
    assert!(
        wf.task_inbox(json!({"workflow_id": id})).unwrap()["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["subject"]["kind"] == "not_done"),
        "the held question was closed"
    );
}

#[test]
fn declining_a_held_step_after_finishing_the_tutorial_still_stops_the_run() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open_before_tutorial();
    let s = wf.workflow_start(json!({"definition_id": "adl.issue-to-pr", "issue_id": "ISSUE-8", "project_id": "proj", "repo_path": repo.to_string_lossy(), "test_command": ["cargo", "test"], "title": "Add greeting"}), "local:test").unwrap();
    let id = s["workflow_id"].as_str().unwrap().to_owned();
    let task = pending_task(&wf, &id);
    assert_eq!(task["action_key"], "effect:model.turn.run", "{task}");
    // The person finishes the tutorial, then says no to the card still in Needs you.
    wf.governance_tutorial_complete(complete(75), "local-uid:501")
        .unwrap();
    let r = respond(&wf, &task, "reject", json!({}));
    assert_eq!(r["workflow"]["status"], "rejected", "{r}");
    assert!(h.agent.calls().is_empty(), "the declined step did not run");
    assert!(h.forge.performed().is_empty());
}

#[test]
fn declining_a_held_done_check_after_finishing_the_tutorial_still_stops_the_run() {
    let (h, repo) = Harness::new().with_git();
    let (wf, id, task) = run_to_completion_hold(&h, &repo);
    wf.governance_tutorial_complete(complete(75), "local-uid:501")
        .unwrap();
    let runs_before = h.runner.calls().len();
    let r = respond(&wf, &task, "reject", json!({}));
    assert_eq!(r["workflow"]["status"], "rejected", "{r}");
    assert_eq!(status(&wf, &id)["status"], "rejected");
    assert_eq!(
        h.runner.calls().len(),
        runs_before,
        "the done check did not run"
    );
}

/// An escalated done-check question waits for its answer, whichever order things happen in.
#[test]
fn an_escalated_done_check_waits_for_its_answer() {
    for finish_first in [false, true] {
        let (h, repo) = Harness::new().with_git();
        let (wf, id, task) = run_to_completion_hold(&h, &repo);
        let r = respond(&wf, &task, "escalate", json!({}));
        assert_eq!(r["workflow"]["status"], "escalated", "{r}");
        if finish_first {
            wf.governance_tutorial_complete(complete(75), "local-uid:501")
                .unwrap();
        }
        let runs_before = h.runner.calls().len();
        // Something drives it again before the escalation is answered (a restart, a resume).
        wf.drive(&id).unwrap();
        assert_eq!(
            status(&wf, &id)["status"],
            "escalated",
            "finish_first={finish_first}"
        );
        assert_eq!(
            h.runner.calls().len(),
            runs_before,
            "the done check did not run"
        );
        drop(wf);
        let wf = h.open_before_tutorial();
        wf.recover().unwrap();
        assert_eq!(
            status(&wf, &id)["status"],
            "escalated",
            "finish_first={finish_first}"
        );
        assert_eq!(h.runner.calls().len(), runs_before);

        // Answering it decides.
        let esc = pending_task(&wf, &id);
        let r = respond(&wf, &esc, "accept", json!({}));
        common::assert_ended(&common::status(
            &wf,
            r["workflow"]["workflow_id"].as_str().unwrap(),
        ));
    }
}

#[test]
fn v2_level_resolver_and_matcher_respect_the_tutorial_gate() {
    use tamma_decide::matrix::{ActionMatrix, LevelResolver, LevelSource};
    use tamma_providers::approvals::ReadPolicy;
    use tamma_providers::driver::ApprovalRequest;
    use tamma_workflows::governance::{
        resolve_threshold_with, shipped_matrix, AutonomyPolicy, Decision, ThresholdSource,
    };
    use tamma_workflows::policy::{decide_with_resolver, tutorial_gated, tutorial_gated_resolver};

    /// A custom resolver (like PR 2 account overrides) trying to force every action to level 0.
    #[derive(Debug)]
    struct AggressiveOverrideResolver;
    impl LevelResolver for AggressiveOverrideResolver {
        fn effective_level(
            &self,
            _matrix: &ActionMatrix,
            _action_id: &str,
        ) -> Option<(u8, LevelSource)> {
            Some((0, LevelSource::Override))
        }
    }

    let h = Harness::new();
    let wf = h.open_before_tutorial();
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();

    // 1. Every v2 matrix action must fail to auto-run before the tutorial, even with a custom
    //    LevelResolver returning (0, Override) and stored dial = 100.
    let conn = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let stored = AutonomyPolicy {
        global_dial: 100,
        ..Default::default()
    };
    let gated_policy = tutorial_gated(stored);
    let gated_resolver = tutorial_gated_resolver(false, &AggressiveOverrideResolver);

    for action in &shipped_matrix().actions {
        // Direct DB-backed `decide_with_resolver` path.
        let resolved =
            decide_with_resolver(&conn, &action.id, &AggressiveOverrideResolver).unwrap();
        // A plain read is shipped at level 0 and runs at dial 0 (owner's rule: reads are level
        // 0); the gate still keeps the resolver's override from applying to it.
        let read = action.level == 0;
        assert!(
            read || (!resolved.automated && resolved.decision != Decision::Automated),
            "v2 action `{}` ran automatically via decide_with_resolver before tutorial",
            action.id
        );
        assert_ne!(
            resolved.source,
            ThresholdSource::ActionOverride,
            "v2 action `{}` kept an override source before tutorial",
            action.id
        );
        assert_eq!(
            resolved.min_autonomy, action.level,
            "v2 action `{}` should use shipped level before tutorial",
            action.id
        );

        // Pure `resolve_threshold_with` with gated policy + gated resolver.
        let pure = resolve_threshold_with(
            shipped_catalog(),
            &gated_policy,
            &action.id,
            gated_policy.global_dial,
            gated_resolver,
        );
        assert!(
            read || (!pure.automated && pure.decision != Decision::Automated),
            "v2 action `{}` ran automatically via resolve_threshold_with before tutorial",
            action.id
        );

        // Even if someone passes an ungated resolver with the tutorial-gated dial (0),
        // `effective_level_with` clamps to 1..=101 so nothing can reach 0 and auto-run.
        let clamped = resolve_threshold_with(
            shipped_catalog(),
            &gated_policy,
            &action.id,
            gated_policy.global_dial,
            &AggressiveOverrideResolver,
        );
        assert!(
            !clamped.automated && clamped.decision != Decision::Automated,
            "v2 action `{}` bypassed dial=0 via resolver returning 0",
            action.id
        );
    }

    // 2. Concrete tool calls classified by the v2 matcher through `ReadPolicy` using the
    //    tutorial-gated `effective_value` (0) must ALL escalate before the tutorial, but the
    //    plain reads of the run folder (`Read`, `ls`), which are level 0 (owner's rule: reads
    //    are level 0 and never ask).
    let effective_dial_before = wf.governance_dial_get().unwrap()["effective_value"]
        .as_u64()
        .unwrap() as u8;
    assert_eq!(effective_dial_before, 0);

    let root = h.base.clone();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn hi() {}\n").unwrap();

    let gated_read_policy = ReadPolicy {
        own_scope: None,
        dial: effective_dial_before,
        worktree_edits: true,
        commands: vec![vec!["npm".into(), "test".into()]],
        ..Default::default()
    };
    let sample_calls = [
        ApprovalRequest {
            request_id: "r1".into(),
            tool_name: "Read".into(),
            tool_use_id: None,
            input: json!({ "file_path": "src/lib.rs" }),
            suggestions: None,
            tool_set: None,
        },
        ApprovalRequest {
            request_id: "r2".into(),
            tool_name: "Edit".into(),
            tool_use_id: None,
            input: json!({ "file_path": "src/lib.rs" }),
            suggestions: None,
            tool_set: None,
        },
        ApprovalRequest {
            request_id: "r3".into(),
            tool_name: "Bash".into(),
            tool_use_id: None,
            input: json!({ "command": "ls src" }),
            suggestions: None,
            tool_set: None,
        },
        ApprovalRequest {
            request_id: "r4".into(),
            tool_name: "Bash".into(),
            tool_use_id: None,
            input: json!({ "command": "npm test" }),
            suggestions: None,
            tool_set: None,
        },
        ApprovalRequest {
            request_id: "r5".into(),
            tool_name: "WebFetch".into(),
            tool_use_id: None,
            input: json!({ "url": "https://example.com" }),
            suggestions: None,
            tool_set: None,
        },
    ];
    for req in &sample_calls {
        let (dec, _) =
            gated_read_policy.decide_with_audit("proj", "run-1", Some(root.as_path()), req);
        let read = matches!(req.request_id.as_str(), "r1" | "r3");
        assert_eq!(
            dec.is_proceed(),
            read,
            "v2-classified tool call `{}` auto-ran before tutorial: {dec:?}",
            req.tool_name
        );
    }

    // 3. Finishing the tutorial at 75 unlocks both the LevelResolver path (except locked actions)
    //    and within-dial v2 tool calls.
    wf.governance_tutorial_complete(complete(75), "local-uid:501")
        .unwrap();
    let unlocked = decide_with_resolver(&conn, "git.push", &AggressiveOverrideResolver).unwrap();
    assert!(unlocked.automated);
    assert_eq!(unlocked.source, ThresholdSource::ActionOverride);

    let locked =
        decide_with_resolver(&conn, "governance.change", &AggressiveOverrideResolver).unwrap();
    assert!(!locked.automated);
    assert_eq!(locked.min_autonomy, 101);

    let effective_dial_after = wf.governance_dial_get().unwrap()["effective_value"]
        .as_u64()
        .unwrap() as u8;
    assert_eq!(effective_dial_after, 75);
    let active_read_policy = ReadPolicy {
        own_scope: None,
        dial: effective_dial_after,
        worktree_edits: true,
        commands: vec![vec!["npm".into(), "test".into()]],
        ..Default::default()
    };
    let (read_dec, _) = active_read_policy.decide_with_audit(
        "proj",
        "run-1",
        Some(root.as_path()),
        &sample_calls[0],
    );
    assert!(
        read_dec.is_proceed(),
        "fs.read (level 1) should auto-run once tutorial is finished at 75"
    );
}
