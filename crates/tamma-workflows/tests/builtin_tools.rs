//! Tamma's built-in tools: issues, watchers and wake-ups. Every tool is governed by its own
//! action id through the shared decision module; watchers are durable and per project; a
//! fired watcher wakes only its own project's Tamma, and an idle project runs no model.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::decision::DECISION_MADE_EVENT;
use tamma_workflows::issues::{AlertItem, Issue, IssueComment, LinkedPr, RecordingIssues, Tracker};
use tamma_workflows::ports::{ChatReply, ToolCall};
use tamma_workflows::tools::{ToolCaller, BUILTIN_TOOLS};
use tamma_workflows::Workflows;

const BODY_CANARY: &str = "CANARY_ISSUE_BODY_TEXT";
const COMMENT_CANARY: &str = "CANARY_COMMENT_TEXT";

fn issue(reference: &str) -> Issue {
    Issue {
        tracker: Tracker::Github,
        reference: reference.into(),
        title: "Crash when saving an empty file".into(),
        body: format!("Steps: open, save. {BODY_CANARY}"),
        state: "open".into(),
        labels: vec!["bug".into()],
        comments: vec![IssueComment {
            author: "maintainer".into(),
            body: "Seen on 0.1.12 too.".into(),
            created_at: "2026-11-30T10:00:00Z".into(),
        }],
        linked_prs: vec![LinkedPr {
            reference: "acme/app#7".into(),
            url: "https://github.com/acme/app/pull/7".into(),
            state: "open".into(),
        }],
        url: "https://github.com/acme/app/issues/12".into(),
        updated_at: "2026-11-30T10:00:00Z".into(),
    }
}

fn tamma(project: &str) -> ToolCaller {
    ToolCaller::Tamma {
        project_id: project.into(),
        orc_id: "orc-test".into(),
    }
}

fn agent(project: &str) -> ToolCaller {
    ToolCaller::Agent {
        project_id: project.into(),
        thread_id: "thread-1".into(),
    }
}

fn dial(wf: &Workflows, value: u8) {
    wf.governance_dial_set(json!({"value": value}), "local:test")
        .unwrap();
}

/// Records every wake the runtime asks the host for.
fn recording_waker(wf: &Workflows) -> Arc<Mutex<Vec<(String, String)>>> {
    let woken = Arc::new(Mutex::new(Vec::new()));
    let sink = woken.clone();
    wf.set_waker(Arc::new(move |project: String, message: String| {
        sink.lock().unwrap().push((project, message));
    }));
    woken
}

fn open_with_issues(h: &Harness) -> (Workflows, Arc<RecordingIssues>) {
    let wf = h.open();
    let issues = RecordingIssues::new();
    issues.add(issue("acme/app#12"));
    wf.set_issue_tracker(issues.clone());
    (wf, issues)
}

fn args_for(tool: &str) -> Value {
    match tool {
        "issue.read" => json!({"issue": "acme/app#12"}),
        "issue.update" => json!({"issue": "acme/app#12", "comment": "On it."}),
        "watch.file" => json!({"path_glob": "src/**/*.rs"}),
        "watch.alert" => json!({"source": "issues", "labels": "bug"}),
        "wake.schedule" => json!({"in_minutes": 30}),
        "watch.list" => json!({}),
        "watch.cancel" => json!({"watch_id": "watch-missing"}),
        other => panic!("{other}"),
    }
}

fn trigger_rows(project: &str, h: &Harness) -> Vec<(String, Value)> {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut stmt = conn
        .prepare("SELECT state, body FROM orc_messages WHERE project_id = ?1 AND channel = 'trigger' ORDER BY seq")
        .unwrap();
    stmt.query_map([project], |r| {
        let body: String = r.get(1)?;
        Ok((r.get(0)?, serde_json::from_str(&body).unwrap()))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

#[test]
fn every_tool_is_governed_by_its_own_action_and_asks_below_the_maximum() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    for t in BUILTIN_TOOLS {
        let out = wf
            .builtin_tool_call(&agent("proj-a"), t.name, args_for(t.name))
            .unwrap();
        assert_eq!(out["status"], "needs_you", "{}: {out}", t.name);
        assert_eq!(out["action_id"], t.action_id);
        assert!(out["decision_id"].as_str().is_some_and(|d| !d.is_empty()));
    }
    assert!(issues.reads().is_empty(), "nothing ran while asking");
    assert!(issues.updates().is_empty());
    assert_eq!(
        wf.builtin_tool_call(
            &ToolCaller::Person {
                project_id: "proj-a".into(),
                principal: "local-uid:1".into(),
                confirmed: false
            },
            "watch.list",
            json!({})
        )
        .unwrap()["status"],
        "needs_you"
    );
    let audits = h.events_of(DECISION_MADE_EVENT);
    for t in BUILTIN_TOOLS {
        let a = audits
            .iter()
            .find(|a| a["actionId"] == t.action_id)
            .unwrap_or_else(|| panic!("audit for {}", t.action_id));
        assert_eq!(a["outcome"], "escalate");
        assert_eq!(a["decisionKind"], "tool_approval");
        assert_eq!(a["projectId"], "proj-a");
        assert_eq!(a["level"], 100);
        assert_eq!(a["dial"], 75);
    }
    let raw = serde_json::to_string(&audits).unwrap();
    assert!(
        !raw.contains("acme/app#12"),
        "audits never carry the subject"
    );
}

#[test]
fn at_the_maximum_dial_tools_run_and_a_person_can_confirm_below_it() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    let person = ToolCaller::Person {
        project_id: "proj-a".into(),
        principal: "local-uid:501".into(),
        confirmed: true,
    };
    let out = wf
        .builtin_tool_call(&person, "issue.read", json!({"issue": "acme/app#12"}))
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    let human = h
        .events_of(DECISION_MADE_EVENT)
        .into_iter()
        .find(|a| a["decider"] == "user")
        .expect("human resolution recorded");
    assert_eq!(human["actionId"], "tool:issue.read");
    assert_eq!(human["choice"], "allow_once");

    // An agent cannot confirm for itself: only the person's verified session can.
    let out = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "issue.read",
            json!({"issue": "acme/app#12"}),
        )
        .unwrap();
    assert_eq!(out["status"], "needs_you");

    dial(&wf, 100);
    for t in BUILTIN_TOOLS {
        let out = wf
            .builtin_tool_call(&agent("proj-a"), t.name, args_for(t.name))
            .map_err(|e| e.message);
        match t.name {
            "watch.cancel" => assert!(out.unwrap_err().contains("not found")),
            _ => assert_eq!(out.unwrap()["status"], "completed", "{}", t.name),
        }
    }
    assert_eq!(issues.reads().len(), 2);
    assert_eq!(issues.updates().len(), 1);
}

#[test]
fn a_disabled_tool_is_denied_and_never_runs() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut policy = tamma_workflows::governance::AutonomyPolicy::default();
    policy
        .action_assignments
        .push(tamma_workflows::governance::ActionAssignment {
            action_key: "tool:issue.read".into(),
            min_autonomy: None,
            enabled: Some(false),
        });
    conn.execute(
        "INSERT INTO policy (id, body, updated_at) VALUES (1, ?1, 'now')
         ON CONFLICT (id) DO UPDATE SET body = excluded.body",
        [serde_json::to_string(&policy).unwrap()],
    )
    .unwrap();
    let out = wf
        .builtin_tool_call(&agent("proj-a"), "issue.read", json!({"issue": "#12"}))
        .unwrap();
    assert_eq!(out["status"], "denied", "{out}");
    let person = ToolCaller::Person {
        project_id: "proj-a".into(),
        principal: "local-uid:501".into(),
        confirmed: true,
    };
    let out = wf
        .builtin_tool_call(&person, "issue.read", json!({"issue": "#12"}))
        .unwrap();
    assert_eq!(
        out["status"], "denied",
        "a person cannot confirm a disabled tool"
    );
    assert!(issues.reads().is_empty());
    // A lowered per-action level lets it run without changing the dial.
    let mut policy = tamma_workflows::governance::AutonomyPolicy::default();
    policy
        .action_assignments
        .push(tamma_workflows::governance::ActionAssignment {
            action_key: "tool:issue.read".into(),
            min_autonomy: Some(60),
            enabled: None,
        });
    conn.execute(
        "UPDATE policy SET body = ?1",
        [serde_json::to_string(&policy).unwrap()],
    )
    .unwrap();
    let out = wf
        .builtin_tool_call(&agent("proj-a"), "issue.read", json!({"issue": "#12"}))
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(issues.reads(), vec![("proj-a".into(), "#12".into())]);
}

#[test]
fn issue_read_and_update_go_through_the_connector_and_events_stay_metadata_only() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    dial(&wf, 100);
    let out = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "issue.read",
            json!({"issue": "https://github.com/acme/app/issues/12"}),
        )
        .unwrap();
    let r = &out["result"];
    assert_eq!(r["title"], "Crash when saving an empty file");
    assert!(r["body"].as_str().unwrap().contains(BODY_CANARY));
    assert_eq!(r["labels"], json!(["bug"]));
    assert_eq!(r["comments"][0]["author"], "maintainer");
    assert_eq!(r["linked_prs"][0]["reference"], "acme/app#7");

    let out = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "issue.update",
            json!({"issue": "acme/app#12", "comment": COMMENT_CANARY, "labels_add": ["in progress"], "link_pr": "#7", "command_id": "upd-1"}),
        )
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    let again = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "issue.update",
            json!({"issue": "acme/app#12", "comment": COMMENT_CANARY, "labels_add": ["in progress"], "link_pr": "#7", "command_id": "upd-1"}),
        )
        .unwrap();
    assert_eq!(again["result"]["replayed"], true, "a retry replays");
    let updates = issues.updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].project_id, "proj-a");
    assert_eq!(updates[0].change.comment.as_deref(), Some(COMMENT_CANARY));
    assert_eq!(updates[0].change.link_pr.as_deref(), Some("#7"));

    let all = serde_json::to_string(
        &h.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.payload.clone())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(!all.contains(BODY_CANARY), "issue text never enters events");
    assert!(
        !all.contains(COMMENT_CANARY),
        "comment text never enters events"
    );
    let done = h.events_of("ORC.BUILTIN_TOOL.COMPLETED");
    assert_eq!(done.len(), 3);
    assert_eq!(done[1]["detail"]["change"]["comment"], true);
}

#[test]
fn without_a_connected_tracker_issue_tools_explain_how_to_connect() {
    let h = Harness::new();
    let wf = h.open();
    dial(&wf, 100);
    let err = wf
        .builtin_tool_call(&tamma("proj-a"), "issue.read", json!({"issue": "#1"}))
        .unwrap_err();
    assert!(
        err.message.contains("Connect GitHub or Linear"),
        "{}",
        err.message
    );
}

#[test]
fn watchers_are_durable_and_belong_to_one_project() {
    let h = Harness::new();
    let (wf, _) = open_with_issues(&h);
    dial(&wf, 100);
    let created = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "wake.schedule",
            json!({"cron": "0 9 * * 1-5", "label": "Morning triage"}),
        )
        .unwrap();
    let watch_id = created["result"]["watch"]["watch_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wf.builtin_tool_call(
        &agent("proj-a"),
        "watch.file",
        json!({"path_glob": "src/**"}),
    )
    .unwrap();
    wf.builtin_tool_call(
        &tamma("proj-b"),
        "watch.alert",
        json!({"source": "security_alerts"}),
    )
    .unwrap();
    drop(wf);

    let wf = h.open();
    wf.recover().unwrap();
    let a = wf
        .builtin_tool_call(&tamma("proj-a"), "watch.list", json!({}))
        .unwrap();
    let list = a["result"]["watchers"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{a}");
    assert!(list.iter().all(|w| w["project_id"] == "proj-a"));
    assert_eq!(list[0]["label"], "Morning triage");
    assert!(list[0]["next_at"].as_str().is_some());
    let b = wf
        .builtin_tool_call(&tamma("proj-b"), "watch.list", json!({}))
        .unwrap();
    assert_eq!(b["result"]["watchers"].as_array().unwrap().len(), 1);

    let err = wf
        .builtin_tool_call(
            &tamma("proj-b"),
            "watch.cancel",
            json!({"watch_id": watch_id}),
        )
        .unwrap_err();
    assert!(
        err.message.contains("not found"),
        "another project cannot cancel it"
    );
    let cancelled = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "watch.cancel",
            json!({"watch_id": watch_id}),
        )
        .unwrap();
    assert_eq!(cancelled["result"]["watch"]["state"], "cancelled");
    assert_eq!(h.events_of("ORC.WATCH.CANCELLED").len(), 1);
}

#[test]
fn a_wake_up_wakes_only_its_project_and_an_idle_project_runs_no_model() {
    let h = Harness::new();
    let (wf, _) = open_with_issues(&h);
    let woken = recording_waker(&wf);
    dial(&wf, 100);
    wf.builtin_tool_call(
        &tamma("proj-a"),
        "wake.schedule",
        json!({"in_minutes": 10, "label": "Check CI"}),
    )
    .unwrap();
    wf.builtin_tool_call(
        &tamma("proj-b"),
        "wake.schedule",
        json!({"in_minutes": 120}),
    )
    .unwrap();

    // Idle: ticks before anything is due fire nothing and call no model.
    for _ in 0..5 {
        h.clock.advance(60_000);
        assert_eq!(wf.watch_tick().unwrap()["fired"], json!([]));
    }
    assert!(h.chat.calls().is_empty(), "an idle project costs nothing");

    h.clock.advance(6 * 60_000);
    let fired = wf.watch_tick().unwrap();
    assert_eq!(fired["fired"].as_array().unwrap().len(), 1, "{fired}");
    let woken_now = woken.lock().unwrap().clone();
    assert_eq!(woken_now.len(), 1);
    assert_eq!(woken_now[0].0, "proj-a");
    assert!(
        trigger_rows("proj-b", &h).is_empty(),
        "the other project was not touched"
    );
    let rows = trigger_rows("proj-a", &h);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1["text"], "Scheduled wake-up \"Check CI\".");
    let received = h.events_of("ORC.TRIGGER.RECEIVED");
    assert_eq!(received[0]["projectId"], "proj-a");
    assert!(h.chat.calls().is_empty(), "recording a wake runs no model");

    // The host runs the woken project's Tamma: one turn, for that project only.
    let message_id = woken_now[0].1.clone();
    let out = wf.orc_wake("proj-a", &message_id).unwrap();
    assert!(out["reply"].as_str().is_some(), "{out}");
    let calls = h.chat.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].project_id, "proj-a");
    assert!(calls[0].prompt.contains("Scheduled wake-up \"Check CI\"."));
    assert_eq!(
        wf.orc_wake("proj-a", &message_id).unwrap()["state"],
        "already_handled",
        "a wake runs at most once"
    );
    assert!(
        wf.orc_wake("proj-b", &message_id).is_err(),
        "another project cannot run it"
    );
    assert_eq!(h.chat.calls().len(), 1);
    // A one-off wake-up finishes; nothing fires again.
    h.clock.advance(60 * 60_000);
    assert_eq!(wf.watch_tick().unwrap()["fired"], json!([]));
}

#[test]
fn a_restart_redelivers_unstarted_wakes_and_never_reruns_an_interrupted_one() {
    let h = Harness::new();
    let (wf, _) = open_with_issues(&h);
    dial(&wf, 100);
    wf.builtin_tool_call(
        &tamma("proj-a"),
        "wake.schedule",
        json!({"cron": "*/5 * * * *"}),
    )
    .unwrap();
    h.clock.advance(6 * 60_000);
    // No waker installed (host down): the wake is recorded and waits.
    assert_eq!(
        wf.watch_tick().unwrap()["fired"].as_array().unwrap().len(),
        1
    );
    drop(wf);

    let wf = h.open();
    let woken = recording_waker(&wf);
    let report = wf.recover().unwrap();
    assert_eq!(report["wakes_redelivered"], 1);
    assert_eq!(woken.lock().unwrap().len(), 1);
    // The same occurrence never fires twice.
    assert_eq!(wf.watch_tick().unwrap()["fired"], json!([]));

    // Simulate a crash during the turn: the wake is `waking` when the daemon stops.
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.execute(
        "UPDATE orc_messages SET state = 'waking' WHERE channel = 'trigger'",
        [],
    )
    .unwrap();
    drop(wf);
    let wf = h.open();
    let woken = recording_waker(&wf);
    assert_eq!(wf.recover().unwrap()["wakes_redelivered"], 0);
    assert!(woken.lock().unwrap().is_empty());
    assert_eq!(trigger_rows("proj-a", &h)[0].0, "interrupted");
    assert_eq!(h.events_of("ORC.TRIGGER.INTERRUPTED").len(), 1);
    assert!(h.chat.calls().is_empty());
}

#[test]
fn file_and_alert_watchers_fire_on_change_after_a_quiet_baseline() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    let woken = recording_waker(&wf);
    let folder = h.base.join("project-a");
    std::fs::create_dir_all(folder.join("src")).unwrap();
    std::fs::write(folder.join("src/lib.rs"), "fn a() {}\n").unwrap();
    let root = folder.clone();
    wf.set_project_folder(Arc::new(move |p: &str| {
        Ok((p == "proj-a").then(|| root.clone()))
    }));
    dial(&wf, 100);
    wf.builtin_tool_call(
        &tamma("proj-a"),
        "watch.file",
        json!({"path_glob": "src/**/*.rs", "label": "Rust sources"}),
    )
    .unwrap();
    issues.push_search(vec![AlertItem {
        key: "#3".into(),
        updated_at: "t1".into(),
        labels: vec![],
    }]);
    wf.builtin_tool_call(
        &tamma("proj-a"),
        "watch.alert",
        json!({"labels": "bug", "interval_minutes": 5}),
    )
    .unwrap();

    assert_eq!(
        wf.watch_tick().unwrap()["fired"],
        json!([]),
        "baseline only"
    );
    assert_eq!(
        wf.watch_tick().unwrap()["fired"],
        json!([]),
        "nothing changed"
    );
    std::fs::write(folder.join("src/new.rs"), "fn b() {}\n").unwrap();
    std::fs::write(folder.join("README.md"), "not watched\n").unwrap();
    let fired = wf.watch_tick().unwrap();
    assert_eq!(fired["fired"].as_array().unwrap().len(), 1, "{fired}");
    let rows = trigger_rows("proj-a", &h);
    assert_eq!(rows[0].1["watch_kind"], "file");
    assert_eq!(rows[0].1["count"], 2);
    assert!(
        !rows[0].1.to_string().contains("fn b()"),
        "no file contents"
    );

    issues.push_search(vec![
        AlertItem {
            key: "#3".into(),
            updated_at: "t1".into(),
            labels: vec![],
        },
        AlertItem {
            key: "#4".into(),
            updated_at: "t2".into(),
            labels: vec![],
        },
    ]);
    assert_eq!(wf.watch_tick().unwrap()["fired"], json!([]), "not due yet");
    h.clock.advance(5 * 60_000);
    let fired = wf.watch_tick().unwrap();
    assert_eq!(fired["fired"].as_array().unwrap().len(), 1, "{fired}");
    let rows = trigger_rows("proj-a", &h);
    assert_eq!(rows[1].1["keys"], json!(["#4"]));
    assert_eq!(woken.lock().unwrap().len(), 2);
    assert!(woken.lock().unwrap().iter().all(|(p, _)| p == "proj-a"));
}

#[test]
fn tamma_calls_its_tools_from_chat_through_the_same_gateway() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    h.chat.push(ChatReply {
        text: String::new(),
        tool_calls: vec![ToolCall {
            tool: "issue.read".into(),
            args: json!({"issue": "acme/app#12"}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let out = wf
        .orc_chat(
            json!({"text": "What is issue 12 about?", "project_id": "proj-a"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(
        out["tool_results"][0]["status"], "approval_required",
        "{out}"
    );
    assert_eq!(out["tool_results"][0]["action_key"], "tool:issue.read");
    assert!(issues.reads().is_empty());

    dial(&wf, 100);
    h.chat.push(ChatReply {
        text: String::new(),
        tool_calls: vec![ToolCall {
            tool: "issue.read".into(),
            args: json!({"issue": "acme/app#12"}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let out = wf
        .orc_chat(
            json!({"text": "And now?", "project_id": "proj-a"}),
            "local:test",
        )
        .unwrap();
    assert_eq!(out["tool_results"][0]["status"], "completed", "{out}");
    let followup = &h.chat.calls()[3];
    assert!(followup.prompt.contains("Crash when saving an empty file"));
    let tools = wf.orc_tools().unwrap();
    assert!(tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "watch.alert" && t["action_key"] == "tool:watch.alert"));
}
