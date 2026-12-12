//! Tamma's built-in tools: issues, watchers and wake-ups. Every tool is governed by its own
//! action id through the shared decision module; watchers are durable and per project; a
//! fired watcher wakes only its own project's Tamma, and an idle project runs no model.
#![allow(clippy::disallowed_types)]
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
        parent: None,
        children: vec![],
        triaging: false,
        blocked: false,
        source_alert: None,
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

/// A tracked repository whose GitHub `origin` is `slug`.
fn tracked_repo(h: &Harness, name: &str, slug: &str) -> std::path::PathBuf {
    let dir = h.base.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    common::git(&dir, &["init", "-q"]);
    let origin = format!("https://github.com/{slug}.git");
    common::git(&dir, &["remote", "add", "origin", &origin]);
    dir
}

fn open_with_issues(h: &Harness) -> (Workflows, Arc<RecordingIssues>) {
    let wf = h.open();
    // Every project here tracks `acme/app` (and `acme/app-api`, its second repository).
    let repos = vec![
        tracked_repo(h, "app", "acme/app"),
        tracked_repo(h, "app-api", "acme/app-api"),
    ];
    wf.set_project_repos(Arc::new(move |_| Ok(repos.clone())));
    let issues = RecordingIssues::new();
    issues.add(issue("acme/app#12"));
    wf.set_issue_tracker(issues.clone());
    (wf, issues)
}

fn args_for(tool: &str) -> Value {
    match tool {
        "issue.read" => json!({"issue": "acme/app#12"}),
        "issue.update" => json!({"issue": "acme/app#12", "comment": "On it."}),
        "issue.create" => json!({"title": "Add a dark theme", "labels": "feature"}),
        "issue.find" => json!({"kind": "untriaged"}),
        "watch.file" => json!({"path_glob": "src/**/*.rs"}),
        "watch.alert" => json!({"source": "issues", "labels": "bug"}),
        "wake.schedule" => json!({"in_minutes": 30}),
        "watch.list" => json!({}),
        "watch.cancel" => json!({"watch_id": "watch-missing"}),
        "issue.work" => json!({"issue": "acme/app#12"}),
        "providers.limits" | "providers.models" | "chat.history" | "thread.history" => json!({}),
        "context.search" => json!({"query": "decision"}),
        "context.recall" => json!({}),
        "provider.switch" => json!({"target_kind": "self", "next_fallback": true}),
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
    // At dial 0, every built-in tool's v2 level (1..=60) is above the dial and asks.
    dial(&wf, 0);
    let matrix = tamma_workflows::governance::shipped_matrix();
    let asking = || {
        BUILTIN_TOOLS.iter().filter(|t| {
            !matches!(
                t.name,
                "providers.limits"
                    | "providers.models"
                    | "provider.switch"
                    | "context.search"
                    | "context.recall"
            )
        })
    };
    for t in asking() {
        // Agents may not take on, file or look for issues at all (see below); Tamma may,
        // with the person's OK.
        let caller = if matches!(t.name, "issue.work" | "issue.create" | "issue.find") {
            tamma("proj-a")
        } else {
            agent("proj-a")
        };
        let out = wf
            .builtin_tool_call(&caller, t.name, args_for(t.name))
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
    for t in asking() {
        let v2 = matrix
            .resolve_action(t.action_id)
            .unwrap_or_else(|| panic!("v2 action for {}", t.action_id));
        let a = audits
            .iter()
            .find(|a| a["actionId"] == v2.id)
            .unwrap_or_else(|| panic!("audit for {} ({})", t.action_id, v2.id));
        assert_eq!(a["outcome"], "escalate");
        assert_eq!(a["decisionKind"], "tool_approval");
        assert_eq!(a["projectId"], "proj-a");
        assert_eq!(a["level"], v2.level);
        assert_eq!(a["dial"], 0);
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
    // Dial 0 < tracker.read (level 3) so confirming below the dial records a human resolution.
    dial(&wf, 0);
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
    assert_eq!(human["actionId"], "tracker.read");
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
            // Even at the maximum level an agent cannot take on, file or look for an issue.
            "issue.work" | "issue.create" | "issue.find" | "provider.switch" => {
                assert_eq!(out.unwrap()["status"], "denied", "{}", t.name)
            }
            _ => assert_eq!(out.unwrap()["status"], "completed", "{}", t.name),
        }
    }
    // issue.read twice and one issue.update; the refused calls touched nothing.
    assert_eq!(issues.reads().len(), 2);
    assert_eq!(issues.updates().len(), 1);
}

#[test]
fn saved_per_action_levels_are_ignored_and_built_in_levels_apply() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    // An older Tamma could save a per-action "off"; per-action custom levels were removed.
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
    let person = ToolCaller::Person {
        project_id: "proj-a".into(),
        principal: "local-uid:501".into(),
        confirmed: true,
    };
    // The built-in level decides: a person's confirmed call runs.
    let out = wf
        .builtin_tool_call(&person, "issue.read", json!({"issue": "#12"}))
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(issues.reads().len(), 1);
    // A saved lower level does not let an agent skip the built-in level either: at dial 0 a
    // saved level of 0 would have let it run, but tracker.read's built-in level (3) asks.
    dial(&wf, 0);
    let mut policy: tamma_workflows::governance::AutonomyPolicy = serde_json::from_str(
        &conn
            .query_row("SELECT body FROM policy WHERE id = 1", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
    )
    .unwrap();
    policy
        .action_assignments
        .push(tamma_workflows::governance::ActionAssignment {
            action_key: "tool:issue.read".into(),
            min_autonomy: Some(0),
            enabled: None,
        });
    conn.execute(
        "UPDATE policy SET body = ?1",
        [serde_json::to_string(&policy).unwrap()],
    )
    .unwrap();
    let agent_out = wf
        .builtin_tool_call(&agent("proj-a"), "issue.read", json!({"issue": "#12"}))
        .unwrap();
    assert_eq!(agent_out["status"], "needs_you", "{agent_out}");
    assert_eq!(issues.reads().len(), 1, "the agent's call read nothing");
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
fn tamma_never_changes_another_projects_issues_but_may_read_them() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    issues.add(issue("acme/other#5"));
    issues.add(issue("acme/app-api#3"));
    dial(&wf, 100);
    let refused = [
        (
            "issue.update",
            json!({"issue": "acme/other#5", "comment": COMMENT_CANARY}),
        ),
        (
            "issue.update",
            json!({"issue": "acme/app#12", "parent": "acme/other#5"}),
        ),
        (
            "issue.create",
            json!({"title": "Follow-up", "parent": "acme/other#5"}),
        ),
        (
            "issue.work",
            json!({"issue": "https://github.com/acme/other/issues/5"}),
        ),
    ];
    for (tool, args) in refused {
        let out = wf.builtin_tool_call(&tamma("proj-a"), tool, args).unwrap();
        assert_eq!(out["status"], "denied", "{tool}: {out}");
        assert!(
            out["reason"]
                .as_str()
                .unwrap()
                .starts_with("outside-project"),
            "{out}"
        );
    }
    assert!(issues.updates().is_empty(), "nothing reached the tracker");
    let audits = h.events_of(DECISION_MADE_EVENT);
    let outside: Vec<&Value> = audits
        .iter()
        .filter(|a| a["reasonCode"] == "outside_project")
        .collect();
    assert_eq!(outside.len(), 4);
    for a in outside {
        assert_eq!(a["actionId"], "tracker.write.outside");
        assert!(!a.to_string().contains("acme/other"), "{a}");
    }
    // Reading another project's issue is fine.
    let out = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "issue.read",
            json!({"issue": "acme/other#5"}),
        )
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    // Both of the project's own repositories are its own.
    for slug in ["acme/app#12", "acme/app-api#3"] {
        let out = wf
            .builtin_tool_call(
                &tamma("proj-a"),
                "issue.update",
                json!({"issue": slug, "comment": "On it."}),
            )
            .unwrap();
        assert_eq!(out["status"], "completed", "{slug}: {out}");
    }
    // People and agents are not changed by this rule (the tracker keeps its own).
    let out = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "issue.update",
            json!({"issue": "acme/other#5", "comment": "x"}),
        )
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
}

const TITLE_CANARY: &str = "CANARY_NEW_TITLE";

fn person(confirmed: bool) -> ToolCaller {
    ToolCaller::Person {
        project_id: "proj-a".into(),
        principal: "local-uid:501".into(),
        confirmed,
    }
}

/// Stores a per-action "off" the way an older Tamma saved it (custom levels are now ignored).
fn save_legacy_off(h: &Harness, action_key: &str) {
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut policy = tamma_workflows::governance::AutonomyPolicy::default();
    policy
        .action_assignments
        .push(tamma_workflows::governance::ActionAssignment {
            action_key: action_key.into(),
            min_autonomy: None,
            enabled: Some(false),
        });
    conn.execute(
        "INSERT INTO policy (id, body, updated_at) VALUES (1, ?1, 'now')
         ON CONFLICT (id) DO UPDATE SET body = excluded.body",
        [serde_json::to_string(&policy).unwrap()],
    )
    .unwrap();
}

#[test]
fn issue_create_and_find_are_gated_like_issue_update() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    // Dial 0 < tracker.read (3) and tracker.issue.create (65), so both ask until confirmed.
    dial(&wf, 0);
    let create = json!({"title": TITLE_CANARY, "body": BODY_CANARY, "labels": ["feature"], "command_id": "new-1"});
    // Below the maximum, Tamma is asked to wait for the person; nothing runs.
    for caller in [tamma("proj-a"), person(false)] {
        let out = wf
            .builtin_tool_call(&caller, "issue.create", create.clone())
            .unwrap();
        assert_eq!(out["status"], "needs_you", "{out}");
        assert_eq!(out["action_id"], "tool:issue.create");
        let out = wf
            .builtin_tool_call(&caller, "issue.find", json!({"kind": "ready"}))
            .unwrap();
        assert_eq!(out["status"], "needs_you", "{out}");
        assert_eq!(out["action_id"], "tool:issue.find");
    }
    assert!(issues.creates().is_empty());
    // A person's confirmation runs it, and counts as confirmed for the tracker's own rules.
    let out = wf
        .builtin_tool_call(&person(true), "issue.create", create.clone())
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(
        out["result"]["tracker"], "linear",
        "Linear is bound, so it is the target"
    );
    let made = issues.creates();
    assert_eq!(made.len(), 1);
    assert!(made[0].confirmed);
    assert_eq!(made[0].issue.title, TITLE_CANARY);
    // At the maximum level Tamma runs both; its calls are not a person's confirmation, and a
    // retry with the same command id files nothing new.
    dial(&wf, 100);
    let again = wf
        .builtin_tool_call(&tamma("proj-a"), "issue.create", create.clone())
        .unwrap();
    assert_eq!(again["result"]["reference"], out["result"]["reference"]);
    assert_eq!(issues.creates().len(), 1);
    // Agents can't file or look for issues at any level.
    for (tool, args) in [
        ("issue.create", create.clone()),
        ("issue.find", json!({"kind": "ready"})),
    ] {
        let out = wf.builtin_tool_call(&agent("proj-a"), tool, args).unwrap();
        assert_eq!(out["status"], "denied", "{out}");
        assert!(
            out["reason"].as_str().unwrap().contains("Agents cannot"),
            "{out}"
        );
    }
    assert_eq!(issues.creates().len(), 1);
    let child = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "issue.create",
            json!({"title": "Part one", "parent": "acme/app#12"}),
        )
        .unwrap();
    assert_eq!(child["status"], "completed", "{child}");
    assert_eq!(
        child["result"]["tracker"], "github",
        "a parent decides the tracker"
    );
    assert_eq!(child["result"]["parent"], "acme/app#12");
    assert!(!issues.creates()[1].confirmed);

    // Events stay metadata-only: no titles, no bodies.
    let all = serde_json::to_string(
        &h.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.payload.clone())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(!all.contains(TITLE_CANARY) && !all.contains(BODY_CANARY));
    // Bad arguments never reach the tracker.
    for bad in [
        json!({"title": ""}),
        json!({"title": "x", "source_alert": "nope"}),
        json!({"title": "x", "project_id": "other"}),
    ] {
        assert!(wf
            .builtin_tool_call(&tamma("proj-a"), "issue.create", bad)
            .is_err());
    }
    for bad in [
        json!({"kind": "all"}),
        json!({"kind": "ready", "limit": 0}),
        json!({"kind": "ready", "limit": 51}),
    ] {
        assert!(wf
            .builtin_tool_call(&tamma("proj-a"), "issue.find", bad)
            .is_err());
    }
    assert_eq!(issues.creates().len(), 2);

    // A saved per-action "off" from an older Tamma is ignored (built-in levels only), and it
    // never opens anything up: an agent still can never file or look for an issue.
    save_legacy_off(&h, "tool:issue.create");
    let out = wf
        .builtin_tool_call(&agent("proj-a"), "issue.create", create)
        .unwrap();
    assert_eq!(out["status"], "denied", "{out}");
    save_legacy_off(&h, "tool:issue.find");
    let out = wf
        .builtin_tool_call(&agent("proj-a"), "issue.find", json!({"kind": "ready"}))
        .unwrap();
    assert_eq!(out["status"], "denied", "{out}");
    assert_eq!(issues.creates().len(), 2);
}

#[test]
fn issue_create_asks_at_dial_64_and_runs_at_default_dial_75() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    let create = json!({"title": "Dial boundary check", "command_id": "dial-64-75"});

    // tracker.issue.create ships at level 65: dial 64 asks, default dial 75 runs.
    dial(&wf, 64);
    let out = wf
        .builtin_tool_call(&tamma("proj-a"), "issue.create", create.clone())
        .unwrap();
    assert_eq!(out["status"], "needs_you", "{out}");
    assert_eq!(out["action_id"], "tool:issue.create");
    assert!(issues.creates().is_empty());

    dial(&wf, 75);
    let out = wf
        .builtin_tool_call(&tamma("proj-a"), "issue.create", create)
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(issues.creates().len(), 1);
}

#[test]
fn issue_find_keeps_every_label_and_converted_alerts_leave_the_list() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    dial(&wf, 100);
    let mut ready = issue("acme/app#20");
    ready.labels = vec![
        "Frontend".into(),
        "tamma:ui-bug".into(),
        "tamma:auto".into(),
        "urgent".into(),
    ];
    ready.updated_at = "2026-12-01T00:00:00Z".into();
    issues.add(ready);
    // A person's `blocked` label lowers priority later; it never decides readiness.
    let mut labelled = issue("acme/app#21");
    labelled.labels = vec!["tamma:ui-bug".into(), "blocked".into(), "tamma:auto".into()];
    issues.add(labelled);
    // Fully triaged but marked as being worked on: not ready.
    let mut busy = issue("acme/app#22");
    busy.labels = vec![
        "tamma:ui-bug".into(),
        "tamma:auto".into(),
        "tamma:processing".into(),
    ];
    issues.add(busy);
    issues.add_alert(tamma_workflows::issues::AlertSummary {
        alert: tamma_workflows::issues::AlertRef {
            source: tamma_workflows::issues::AlertKind::Dependabot,
            repo: "acme/app".into(),
            number: 5,
        },
        title: "A vulnerable dependency".into(),
        severity: Some("high".into()),
        open: true,
        updated_at: "2026-12-02T00:00:00Z".into(),
        url: String::new(),
        triage: None,
    });

    let out = wf
        .builtin_tool_call(&tamma("proj-a"), "issue.find", json!({"kind": "ready"}))
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    let items = out["result"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{out}");
    assert_eq!(items[0]["kind"], "issue");
    assert_eq!(items[0]["reference"], "acme/app#20");
    assert_eq!(
        items[0]["labels"],
        json!(["Frontend", "tamma:ui-bug", "tamma:auto", "urgent"])
    );
    assert_eq!(items[1]["reference"], "acme/app#21");
    assert_eq!(
        items[1]["labels"],
        json!(["tamma:ui-bug", "blocked", "tamma:auto"])
    );
    assert!(
        !out.to_string().contains(BODY_CANARY),
        "summaries carry no body"
    );

    // Untriaged: the issue with only a person's `bug` label, and the alert.
    let untriaged = |wf: &Workflows| -> Vec<String> {
        let out = wf
            .builtin_tool_call(&tamma("proj-a"), "issue.find", json!({"kind": "untriaged"}))
            .unwrap();
        out["result"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| match i["kind"].as_str() {
                Some("alert") => format!("alert {}", i["alert"]["number"]),
                _ => i["reference"].as_str().unwrap().to_owned(),
            })
            .collect()
    };
    assert_eq!(untriaged(&wf), ["alert 5", "acme/app#12"]);
    // An issue made from the alert converts it, so it is no longer untriaged.
    let out = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "issue.create",
            json!({"title": "Update the vulnerable dependency", "source_alert": "dependabot:acme/app#5"}),
        )
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    let alert = tamma_workflows::issues::AlertRef::parse("dependabot:acme/app#5").unwrap();
    let (state, made, _) = wf.alert_triage("proj-a", &alert).unwrap().unwrap();
    assert_eq!(state, tamma_workflows::issues::AlertTriageState::Converted);
    assert_eq!(made.as_deref(), out["result"]["reference"].as_str());
    // The new issue has no Tamma labels yet, so it is untriaged itself (newest first: it
    // has no update time, so it sorts last).
    assert_eq!(untriaged(&wf), ["acme/app#12", "ENG-1"]);

    // A source that fails is noted; the others still answer.
    issues.fail_finds(Some("GitHub did not answer"));
    let out = wf
        .builtin_tool_call(&tamma("proj-a"), "issue.find", json!({"kind": "untriaged"}))
        .unwrap();
    assert_eq!(out["status"], "completed");
    let notes = out["result"]["notes"].as_array().unwrap();
    assert!(notes.iter().any(|n| n["tracker"] == "github"), "{out}");
}

#[test]
fn issue_create_explains_when_the_tracker_cannot_create_yet() {
    let h = Harness::new();
    let wf = h.open();
    dial(&wf, 100);
    // No GitHub and no Linear: the project's issues would go to the local tracker, which
    // cannot store them until it lands.
    let none = RecordingIssues::new();
    none.set_serves(Tracker::Github, false);
    none.set_serves(Tracker::Linear, false);
    wf.set_issue_tracker(none.clone());
    let err = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "issue.create",
            json!({"title": "A thing"}),
        )
        .unwrap_err();
    assert!(
        err.message.contains("can't create issues yet"),
        "{}",
        err.message
    );
    assert!(none.creates().is_empty());
    let out = wf
        .builtin_tool_call(&tamma("proj-a"), "issue.find", json!({"kind": "ready"}))
        .unwrap();
    assert_eq!(out["result"]["items"], json!([]));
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
    assert_eq!(
        wf.watch_tick().unwrap()["fired"],
        json!([]),
        "files are checked at most every 2 minutes"
    );
    h.clock.advance(2 * 60_000);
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
    h.clock.advance(3 * 60_000);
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
    // Dial 0 < tracker.read (level 3) so the first call asks for approval.
    dial(&wf, 0);
    h.chat.push(ChatReply {
        models: Default::default(),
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
        models: Default::default(),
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
    // Issue text reaches Tamma only fenced as untrusted data, with the rule for it.
    assert!(followup
        .prompt
        .contains(tamma_workflows::issues::UNTRUSTED_NOTE));
    // Strip every properly closed fenced block; issue title and body must appear inside fences
    // and never outside them.
    let (mut fenced, mut outside, mut rest) =
        (String::new(), String::new(), followup.prompt.as_str());
    while let Some(open) = rest.find("<untrusted_issue_data>") {
        outside.push_str(&rest[..open]);
        let after_open = &rest[open + "<untrusted_issue_data>".len()..];
        let close = after_open
            .find("</untrusted_issue_data>")
            .expect("every untrusted fence is closed");
        fenced.push_str(&after_open[..close]);
        rest = &after_open[close + "</untrusted_issue_data>".len()..];
    }
    outside.push_str(rest);
    assert!(
        fenced.contains("Crash when saving an empty file"),
        "issue title missing from fenced blocks: {fenced}"
    );
    assert!(
        fenced.contains(BODY_CANARY),
        "issue body missing from fenced blocks: {fenced}"
    );
    assert!(
        !outside.contains("Crash when saving an empty file"),
        "issue title appeared outside a fence: {outside}"
    );
    assert!(
        !outside.contains(BODY_CANARY),
        "issue body appeared outside a fence: {outside}"
    );
    let tools = wf.orc_tools().unwrap();
    assert!(tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "watch.alert" && t["action_key"] == "tool:watch.alert"));
}

fn file_project(h: &Harness) -> (Workflows, std::path::PathBuf) {
    let (wf, _) = open_with_issues(h);
    let folder = h.base.join("project-files");
    std::fs::create_dir_all(folder.join("tmp")).unwrap();
    let root = folder.clone();
    wf.set_project_folder(Arc::new(move |p: &str| {
        Ok((p == "proj-a").then(|| root.clone()))
    }));
    dial(&wf, 100);
    (wf, folder)
}

#[test]
fn a_file_change_back_to_an_earlier_state_still_fires() {
    let h = Harness::new();
    let (wf, folder) = file_project(&h);
    wf.builtin_tool_call(
        &tamma("proj-a"),
        "watch.file",
        json!({"path_glob": "tmp/*.txt"}),
    )
    .unwrap();
    assert_eq!(wf.watch_tick().unwrap()["fired"], json!([]), "baseline");
    // Add, remove, add another, remove: the folder returns to its first state twice.
    let steps: [(&str, bool); 4] = [
        ("a.txt", true),
        ("a.txt", false),
        ("b.txt", true),
        ("b.txt", false),
    ];
    for (n, (name, add)) in steps.into_iter().enumerate() {
        let path = folder.join("tmp").join(name);
        if add {
            std::fs::write(&path, "x").unwrap();
        } else {
            std::fs::remove_file(&path).unwrap();
        }
        h.clock.advance(2 * 60_000);
        let fired = wf.watch_tick().unwrap();
        assert_eq!(
            fired["fired"].as_array().unwrap().len(),
            1,
            "change {n} fires: {fired}"
        );
        // Nothing new: nothing fires.
        h.clock.advance(2 * 60_000);
        assert_eq!(wf.watch_tick().unwrap()["fired"], json!([]));
    }
    assert_eq!(trigger_rows("proj-a", &h).len(), 4);
}

#[test]
fn repeating_wake_ups_run_at_most_every_five_minutes() {
    let h = Harness::new();
    let (wf, _) = open_with_issues(&h);
    dial(&wf, 100);
    for cron in ["* * * * *", "0,1 * * * *", "*/2 * * * *"] {
        let e = wf
            .builtin_tool_call(&tamma("proj-a"), "wake.schedule", json!({"cron": cron}))
            .unwrap_err();
        assert!(
            e.message.contains("every 5 minutes"),
            "{cron}: {}",
            e.message
        );
    }
    for cron in ["*/5 * * * *", "0 9 * * 1-5"] {
        let out = wf
            .builtin_tool_call(&tamma("proj-a"), "wake.schedule", json!({"cron": cron}))
            .unwrap();
        assert_eq!(out["status"], "completed", "{cron}: {out}");
    }
}

#[test]
fn missed_wake_ups_collapse_into_one_late_wake_up() {
    let h = Harness::new();
    let (wf, _) = open_with_issues(&h);
    dial(&wf, 100);
    wf.builtin_tool_call(
        &tamma("proj-a"),
        "wake.schedule",
        json!({"cron": "0 * * * *", "label": "Hourly"}),
    )
    .unwrap();
    // Five hourly runs pass while nothing ticks (Tamma was offline).
    h.clock.advance(5 * 60 * 60_000 + 10 * 60_000);
    let fired = wf.watch_tick().unwrap();
    assert_eq!(fired["fired"].as_array().unwrap().len(), 1, "{fired}");
    assert_eq!(wf.watch_tick().unwrap()["fired"], json!([]));
    let rows = trigger_rows("proj-a", &h);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1["late"], true);
}

#[test]
fn a_project_has_at_most_fifty_watchers() {
    let h = Harness::new();
    let (wf, _) = open_with_issues(&h);
    dial(&wf, 100);
    for _ in 0..tamma_workflows::watch::MAX_WATCHERS_PER_PROJECT {
        let out = wf
            .builtin_tool_call(&tamma("proj-a"), "wake.schedule", json!({"in_minutes": 30}))
            .unwrap();
        assert_eq!(out["status"], "completed");
    }
    let e = wf
        .builtin_tool_call(&tamma("proj-a"), "wake.schedule", json!({"in_minutes": 30}))
        .unwrap_err();
    assert!(e.message.contains("cancel one first"), "{}", e.message);
    // Another project has its own allowance.
    let out = wf
        .builtin_tool_call(&tamma("proj-b"), "wake.schedule", json!({"in_minutes": 30}))
        .unwrap();
    assert_eq!(out["status"], "completed");
}

#[test]
fn an_alert_names_ten_issues_at_a_time_and_keeps_the_rest_for_later() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    let _woken = recording_waker(&wf);
    dial(&wf, 100);
    issues.push_search(vec![]);
    wf.builtin_tool_call(
        &tamma("proj-a"),
        "watch.alert",
        json!({"labels": "bug", "interval_minutes": 60}),
    )
    .unwrap();
    assert_eq!(wf.watch_tick().unwrap()["fired"], json!([]), "baseline");
    let items: Vec<AlertItem> = (1..=13)
        .map(|n| AlertItem {
            key: format!("#{n:02}"),
            updated_at: "t1".into(),
            labels: vec![],
        })
        .collect();
    issues.push_search(items);
    h.clock.advance(60 * 60_000);
    assert_eq!(
        wf.watch_tick().unwrap()["fired"].as_array().unwrap().len(),
        1
    );
    // The other three come up on the next short poll, not an hour later, and none is lost.
    h.clock.advance(5 * 60_000);
    assert_eq!(
        wf.watch_tick().unwrap()["fired"].as_array().unwrap().len(),
        1
    );
    let rows = trigger_rows("proj-a", &h);
    assert_eq!(rows[0].1["keys"].as_array().unwrap().len(), 10);
    assert_eq!(rows[1].1["keys"], json!(["#11", "#12", "#13"]));
    h.clock.advance(60 * 60_000);
    assert_eq!(wf.watch_tick().unwrap()["fired"], json!([]));
}

#[test]
fn watcher_calls_by_agents_and_people_show_in_the_activity() {
    let h = Harness::new();
    let (wf, _) = open_with_issues(&h);
    dial(&wf, 100);
    let out = wf
        .builtin_tool_call(&agent("proj-a"), "wake.schedule", json!({"in_minutes": 30}))
        .unwrap();
    let watch_id = out["result"]["watch"]["watch_id"]
        .as_str()
        .unwrap()
        .to_owned();
    wf.builtin_tool_call(&agent("proj-a"), "watch.list", json!({}))
        .unwrap();
    let person = ToolCaller::Person {
        project_id: "proj-a".into(),
        principal: "local-uid:501".into(),
        confirmed: false,
    };
    wf.builtin_tool_call(&person, "watch.cancel", json!({"watch_id": watch_id}))
        .unwrap();
    let done: Vec<(String, String)> = h
        .events_of("ORC.BUILTIN_TOOL.COMPLETED")
        .iter()
        .map(|e| {
            (
                e["tool"].as_str().unwrap().to_owned(),
                e["caller"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        done,
        vec![
            ("wake.schedule".to_owned(), "agent".to_owned()),
            ("watch.list".to_owned(), "agent".to_owned()),
            ("watch.cancel".to_owned(), "person".to_owned()),
        ]
    );
}

#[test]
fn an_alert_watcher_for_another_repository_is_refused_when_created() {
    #[derive(Debug)]
    struct OwnRepoOnly;
    impl tamma_workflows::issues::IssueTracker for OwnRepoOnly {
        fn read(
            &self,
            _: &tamma_workflows::issues::IssueContext,
            _: &tamma_workflows::issues::IssueRef,
        ) -> Result<Issue, tamma_workflows::ports::PortError> {
            Err(tamma_workflows::ports::PortError::fatal("unused"))
        }
        fn update(
            &self,
            _: &tamma_workflows::issues::IssueContext,
            _: &tamma_workflows::issues::IssueRef,
            _: &tamma_workflows::issues::IssueChange,
            _: &str,
            _: bool,
        ) -> Result<Value, tamma_workflows::ports::PortError> {
            Err(tamma_workflows::ports::PortError::fatal("unused"))
        }
        fn search(
            &self,
            _: &tamma_workflows::issues::IssueContext,
            _: &tamma_workflows::issues::AlertQuery,
        ) -> Result<Vec<AlertItem>, tamma_workflows::ports::PortError> {
            Ok(vec![])
        }
        fn check_query(
            &self,
            _: &tamma_workflows::issues::IssueContext,
            q: &tamma_workflows::issues::AlertQuery,
        ) -> Result<(), tamma_workflows::ports::PortError> {
            match q.repo.as_deref() {
                Some(r) if r != "acme/app" => Err(tamma_workflows::ports::PortError::fatal(
                    "Tamma's issue tools work only with this project's repository (acme/app).",
                )),
                _ => Ok(()),
            }
        }
    }
    let h = Harness::new();
    let wf = h.open();
    wf.set_issue_tracker(Arc::new(OwnRepoOnly));
    dial(&wf, 100);
    let e = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "watch.alert",
            json!({"repo": "other/secret", "labels": "bug"}),
        )
        .unwrap_err();
    assert!(e.message.contains("only with this project's repository"));
    let listed = wf
        .builtin_tool_call(&tamma("proj-a"), "watch.list", json!({}))
        .unwrap();
    assert_eq!(listed["result"]["watchers"], json!([]));
    let ok = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "watch.alert",
            json!({"repo": "acme/app", "labels": "bug"}),
        )
        .unwrap();
    assert_eq!(ok["status"], "completed");
}

#[test]
fn a_held_secret_never_leaves_through_a_builtin_tool() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    dial(&wf, 100);
    let _held = tamma_secrets::SecretValue::new("builtin-tool-held-value-77").unwrap();
    let err = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "issue.update",
            json!({"issue": "acme/app#12", "comment": "token is builtin-tool-held-value-77"}),
        )
        .unwrap_err();
    assert!(err.message.contains("secret value"));
    assert!(issues.updates().is_empty(), "nothing was posted");
    assert!(!h
        .events_of("ORC.TOOL.COMPLETED")
        .iter()
        .any(|e| e.to_string().contains("builtin-tool-held-value")));
}

#[test]
fn a_short_held_password_in_tool_arguments_is_refused() {
    let h = Harness::new();
    let (wf, issues) = open_with_issues(&h);
    dial(&wf, 100);
    let _pw = tamma_secrets::SecretValue::new("h7w2").unwrap();
    let err = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "issue.update",
            json!({"issue": "acme/app#12", "comment": "use \"h7w2\" to log in"}),
        )
        .unwrap_err();
    assert!(err.message.contains("secret value"));
    assert!(issues.updates().is_empty());
}

/// A fixed account-limits reading (the daemon wires the provider hub).
struct FixedLimits;

impl tamma_workflows::tools::LimitsSource for FixedLimits {
    fn limits(&self, _project_id: &str) -> Value {
        json!({"nearlyUsedUpPct": 90.0, "accounts": [
            {"accountId": "glm-work", "account": "Work", "provider": "GLM", "state": "out",
             "usedPct": 100.0, "window": "5h", "resetsAt": "2026-12-01T23:39:25Z",
             "resetsAtMs": 1_796_168_365_000_i64, "resetSource": "estimated", "stale": false},
            {"accountId": "claude-work", "account": "Work", "provider": "Claude", "state": "near",
             "usedPct": 92.0, "window": "weekly", "resetsAt": null, "resetsAtMs": null,
             "resetSource": "unknown", "stale": false},
        ]})
    }
}

#[test]
fn providers_limits_runs_at_the_default_level_and_returns_metadata_only() {
    let h = Harness::new();
    let wf = h.open();
    // Without a provider hub the tool still answers (no accounts known).
    let out = wf
        .builtin_tool_call(&tamma("proj-a"), "providers.limits", json!({}))
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["result"]["accounts"], json!([]));

    wf.set_limits_source(Arc::new(FixedLimits));
    for caller in [tamma("proj-a"), agent("proj-a")] {
        let out = wf
            .builtin_tool_call(&caller, "providers.limits", json!({}))
            .unwrap();
        assert_eq!(out["status"], "completed", "{out}");
        assert_eq!(out["action_id"], "tool:providers.limits");
        let accounts = out["result"]["accounts"].as_array().unwrap();
        assert_eq!(accounts[0]["state"], "out");
        assert_eq!(accounts[0]["resetsAt"], "2026-12-01T23:39:25Z");
        assert_eq!(accounts[1]["resetSource"], "unknown");
    }
    // Closed schema: no arguments.
    assert!(wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "providers.limits",
            json!({"account": "x"})
        )
        .is_err());
    // Audit and completion events carry counts, not the reading.
    let done = h.events_of("ORC.BUILTIN_TOOL.COMPLETED");
    let last = done.last().unwrap();
    assert_eq!(last["tool"], "providers.limits");
    assert_eq!(last["detail"], json!({"accounts": 2}));
    let raw = serde_json::to_string(&h.events_of(DECISION_MADE_EVENT)).unwrap()
        + &serde_json::to_string(&done).unwrap();
    assert!(!raw.contains("glm-work") && !raw.contains("23:39"), "{raw}");

    // The rules let it run at the default automation level.
    let outcome = wf
        .builtin_tool_preview("proj-a", "providers.limits")
        .unwrap();
    assert_eq!(format!("{:?}", outcome.outcome), "Proceed");
}

#[test]
fn provider_switch_uses_the_admitted_accounts_governance_level_and_resumes_its_stage() {
    use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};

    let h = Harness::new();
    let mut cfg = h.config();
    let mut providers = HubConfig::new(h.base.join("providers"));
    providers.factory = tamma_providers::drivers::ScriptedFactory::new();
    providers.clock = Arc::new(tamma_providers::clock::ManualClock::new(1_800_000_000_000));
    providers.ambient = AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
    let hub = Arc::new(
        ProviderHub::open(providers, Arc::new(|_| {}), cfg.ports.agent_pids.clone()).unwrap(),
    );
    for id in ["ranked", "outside"] {
        hub.register(
            serde_json::from_value(json!({
                "instance_id": id, "driver": "claude", "account_home": "isolated", "models": ["m"]
            }))
            .unwrap(),
        )
        .unwrap();
    }
    for role in ["orchestrator", "researcher"] {
        hub.set_chain(serde_json::from_value(json!({"chain": {
            "id": role, "scope": {"role": role}, "entries": [{"instance_id": "ranked", "model": "m"}],
        }})).unwrap()).unwrap();
    }
    cfg.ports.hub = Some(hub.clone());
    let wf = Workflows::open(cfg, Arc::new(|_| Ok(()))).unwrap();
    h.seed_finished_tutorial();
    let caller = tamma("proj-a");
    let call = |args| wf.builtin_tool_call(&caller, "provider.switch", args);

    let args = json!({"target_kind": "self", "next_fallback": true});
    dial(&wf, 39);
    assert_eq!(call(args.clone()).unwrap()["status"], "needs_you");
    dial(&wf, 40);
    let inside = call(args).unwrap();
    assert_eq!(inside["status"], "completed");
    assert_eq!(inside["action_id"], "tool:provider.switch");
    h.chat
        .push(serde_json::from_value(json!({"text": "We agreed to keep the API."})).unwrap());
    wf.orc_chat(
        json!({"text": "Report current progress.", "project_id": "proj-a"}),
        "local:test",
    )
    .unwrap();
    let outside = json!({
        "target_kind": "self", "account_id": "outside", "allow_outside_fallback": true,
        "include_chat_history": true,
    });
    assert!(call(outside.clone())
        .unwrap_err()
        .message
        .contains("`ranked`"));

    hub.update(serde_json::from_value(json!({"instance_id": "ranked", "enabled": false})).unwrap())
        .unwrap();
    dial(&wf, 64);
    let below = call(outside.clone()).unwrap();
    assert_eq!(below["status"], "needs_you");
    assert_eq!(below["action_id"], "tool:provider.switch.outside_fallback");
    dial(&wf, 65);
    assert_eq!(
        call(outside).unwrap()["result"]["workflow_id"],
        "orc-proj-a"
    );

    hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "orc-proj-a", "project_id": "proj-a",
            "role": "orchestrator", "input": "Continue",
        }))
        .unwrap(),
    )
    .unwrap();
    let lineage = hub.lineage("orc-proj-a").unwrap();
    let conversation = lineage.handoffs[0]
        .supplied_context
        .as_ref()
        .unwrap()
        .conversation
        .as_deref()
        .unwrap();
    assert!(
        conversation.contains("Report current progress.") && conversation.contains("keep the API."),
        "{conversation}"
    );

    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan", "project_id": "proj-a", "wait": false,
                "brief": "Research the proposal", "context": {"summary": "Research state"},
            }),
            "local:test",
        )
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap();
    let conn = rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let findings = tamma_workflows::documents::DocumentTypeKey::Findings;
    let doc = wf
        .document_register(json!({
            "document_type": "findings", "workflow_id": id,
            "body": tamma_workflows::documents::examples::valid_example(findings)
        }))
        .unwrap();
    let doc_id = doc["document"]["envelope"]["documentId"].as_str().unwrap();
    conn.execute(
        "UPDATE workflows SET accepted = ?2 WHERE workflow_id = ?1",
        rusqlite::params![id, json!({"prior_research":doc_id}).to_string()],
    )
    .unwrap();
    conn.execute(
        "UPDATE workflows SET status = 'waiting', escalation = ?2 WHERE workflow_id = ?1",
        rusqlite::params![
            id,
            json!({"limits":{"generation":1,"stage_id":"research","accounts":[{"id":"ranked"}]}})
                .to_string()
        ],
    )
    .unwrap();
    assert!(wf.builtin_tool_call(&tamma("proj-b"), "provider.switch", json!({
        "target_kind":"workflow", "workflow_id":id, "account_id":"outside", "allow_outside_fallback":true,
    })).is_err());
    let switched = call(json!({
        "target_kind":"workflow", "workflow_id":id, "stage_id":"research",
        "account_id":"outside", "allow_outside_fallback":true, "include_workflow_documents":true,
    }))
    .unwrap();
    assert_eq!(switched["status"], "completed", "{switched}");
    assert_eq!(common::status(&wf, id)["status"], "running");
    let mut turn: tamma_providers::hub::TurnSpec = serde_json::from_value(json!({
        "workflow_id":id, "project_id":"proj-a", "role":"researcher", "input":"Research the proposal",
    })).unwrap();
    turn.stage_id = Some("research".into());
    assert_eq!(
        hub.run_turn(turn).unwrap()["selected"]["instance_id"],
        "outside"
    );
    let lineage = hub.lineage(id).unwrap();
    let supplied = lineage.handoffs[0].supplied_context.as_ref().unwrap();
    assert!(supplied
        .work_state
        .as_deref()
        .unwrap()
        .contains("waiting at stage research"));
    assert_eq!(supplied.documents[0].id.as_deref(), Some(doc_id));
    assert!(!supplied.findings.is_empty());

    // The next stage reads the research findings in its own inputs: the switch names them
    // and does not repeat a clipped copy (#525).
    hub.set_chain(serde_json::from_value(json!({"chain": {
        "id": "analyst", "scope": {"role": "analyst"}, "entries": [{"instance_id": "ranked", "model": "m"}],
    }})).unwrap()).unwrap();
    conn.execute(
        "UPDATE workflows SET accepted = ?2, stage_index = 1, status = 'waiting', escalation = ?3
         WHERE workflow_id = ?1",
        rusqlite::params![
            id,
            json!({"research": doc_id}).to_string(),
            json!({"limits":{"generation":2,"stage_id":"ambiguity","accounts":[{"id":"ranked"}]}})
                .to_string()
        ],
    )
    .unwrap();
    let switched = call(json!({
        "target_kind":"workflow", "workflow_id":id, "stage_id":"ambiguity",
        "account_id":"outside", "allow_outside_fallback":true, "include_workflow_documents":true,
    }))
    .unwrap();
    assert_eq!(switched["status"], "completed", "{switched}");
    let mut turn: tamma_providers::hub::TurnSpec = serde_json::from_value(json!({
        "workflow_id":id, "project_id":"proj-a", "role":"analyst", "input":"Assess the ambiguity",
    }))
    .unwrap();
    turn.stage_id = Some("ambiguity".into());
    assert_eq!(
        hub.run_turn(turn).unwrap()["selected"]["instance_id"],
        "outside"
    );
    let lineage = hub.lineage(id).unwrap();
    let supplied = lineage
        .handoffs
        .last()
        .unwrap()
        .supplied_context
        .as_ref()
        .unwrap();
    assert_eq!(supplied.documents.len(), 1, "{supplied:?}");
    assert_eq!(supplied.documents[0].id.as_deref(), Some(doc_id));
    assert!(
        supplied.documents[0].content.contains("not repeated here"),
        "{supplied:?}"
    );
    assert!(supplied.findings.is_empty(), "{supplied:?}");

    // A saved per-action "off" from an older Tamma is no longer a lever: the built-in level
    // still decides, so below 65 the outside switch asks (it is neither denied nor run).
    let mut policy = tamma_workflows::governance::AutonomyPolicy {
        global_dial: 64,
        ..Default::default()
    };
    policy
        .action_assignments
        .push(tamma_workflows::governance::ActionAssignment {
            action_key: "tool:provider.switch.outside_fallback".into(),
            min_autonomy: None,
            enabled: Some(false),
        });
    conn.execute(
        "UPDATE policy SET body = ?1 WHERE id = 1",
        [serde_json::to_string(&policy).unwrap()],
    )
    .unwrap();
    let asked = call(json!({
        "target_kind": "self", "account_id": "outside", "allow_outside_fallback": true
    }))
    .unwrap();
    assert_eq!(asked["status"], "needs_you", "{asked}");
    assert_eq!(asked["action_id"], "tool:provider.switch.outside_fallback");
}

#[derive(Default)]
struct RecordingModels(Mutex<Vec<Value>>);

impl tamma_workflows::tools::ModelsSource for RecordingModels {
    fn models(
        &self,
        project_id: &str,
        account_id: Option<&str>,
        provider: Option<&str>,
        refresh: bool,
    ) -> Value {
        self.0.lock().unwrap().push(json!({
            "project": project_id, "account_id": account_id, "provider": provider, "refresh": refresh,
        }));
        json!({"refreshed": refresh, "accounts": [{"accountId": "acct", "models": ["catalog-model"]}]})
    }
}

#[test]
fn providers_models_uses_the_callers_project_and_defaults_to_live_discovery() {
    let h = Harness::new();
    let wf = h.open();
    let empty = wf
        .builtin_tool_call(&agent("proj-a"), "providers.models", json!({}))
        .unwrap();
    assert_eq!(empty["result"]["accounts"], json!([]));
    assert_eq!(empty["result"]["refreshed"], true);

    let source = Arc::new(RecordingModels::default());
    wf.set_models_source(source.clone());
    for args in [json!({"project_id": "other"}), json!({"refresh": "false"})] {
        assert!(wf
            .builtin_tool_call(&agent("proj-a"), "providers.models", args)
            .is_err());
    }
    assert!(source.0.lock().unwrap().is_empty());
    dial(&wf, 0);
    let guarded = wf
        .builtin_tool_call(&agent("proj-a"), "providers.models", json!({}))
        .unwrap();
    assert_eq!(guarded["status"], "needs_you");
    assert!(source.0.lock().unwrap().is_empty());
    dial(&wf, 1);
    let out = wf
        .builtin_tool_call(&agent("proj-a"), "providers.models", json!({}))
        .unwrap();
    assert_eq!(out["status"], "completed");
    assert_eq!(out["action_id"], "tool:providers.models");
    assert_eq!(out["result"]["refreshed"], true);

    h.chat.push(ChatReply {
        models: Default::default(),
        text: String::new(),
        tool_calls: vec![ToolCall {
            tool: "providers.models".into(),
            args: json!({"account_id": " acct ", "provider": " kimi-code ", "refresh": false}),
        }],
        provider_instance_id: Some("scripted".into()),
        output_tokens: 1,
    });
    let out = wf
        .orc_chat(
            json!({"text": "List models", "project_id": "proj-b"}),
            "local:test",
        )
        .unwrap();
    let result = &out["tool_results"][0];
    assert_eq!(result["status"], "completed", "{out}");
    assert_eq!(
        result["result"]["accounts"][0]["models"],
        json!(["catalog-model"])
    );
    assert_eq!(
        *source.0.lock().unwrap(),
        vec![
            json!({"project": "proj-a", "account_id": null, "provider": null, "refresh": true}),
            json!({"project": "proj-b", "account_id": "acct", "provider": "kimi-code", "refresh": false}),
        ]
    );
    let tools = wf.orc_tools().unwrap();
    assert!(tools["tools"].as_array().unwrap().iter().any(|t| {
        t["name"] == "providers.models"
            && t["action_key"] == "tool:providers.models"
            && t["kind"] == "read"
    }));
    let completed = h.events_of("ORC.BUILTIN_TOOL.COMPLETED");
    assert_eq!(completed.last().unwrap()["detail"], json!({"accounts": 1}));
    assert!(!completed
        .last()
        .unwrap()
        .to_string()
        .contains("catalog-model"));
}

#[test]
fn providers_models_rejects_invalid_filters_before_discovery() {
    let h = Harness::new();
    let wf = h.open();
    let source = Arc::new(RecordingModels::default());
    wf.set_models_source(source.clone());
    for name in ["account_id", "provider"] {
        for value in [
            String::new(),
            "   ".into(),
            "é".repeat(65),
            "with\nnewline".into(),
            "trailing tab\t".into(),
        ] {
            let err = wf
                .builtin_tool_call(&agent("proj-a"), "providers.models", json!({(name): value}))
                .unwrap_err();
            assert!(err.message.contains(name), "{err:?}");
        }
    }
    assert!(source.0.lock().unwrap().is_empty());
}

#[test]
fn providers_models_uses_the_configured_hub_without_an_override() {
    use tamma_providers::{drivers::ScriptedFactory, AmbientEnv, HubConfig, ProviderHub};

    let h = Harness::new();
    let mut cfg = h.config();
    let factory = ScriptedFactory::new();
    let mut hub_cfg = HubConfig::new(h.base.join("providers"));
    hub_cfg.factory = factory.clone();
    hub_cfg.ambient = AmbientEnv::Fixed(Vec::new());
    let hub = Arc::new(
        ProviderHub::open(hub_cfg, Arc::new(|_| {}), cfg.ports.agent_pids.clone()).unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({
            "instance_id": "kimi-work", "driver": "acpRegistry:kimi-code",
            "models": ["my-model"], "account_home": "isolated",
        }))
        .unwrap(),
    )
    .unwrap();
    cfg.ports.hub = Some(hub);
    let wf = Workflows::open(cfg, tamma_workflows::events::null_sink()).unwrap();
    h.seed_finished_tutorial();
    let out = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "providers.models",
            json!({"refresh": false}),
        )
        .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(out["result"]["accounts"][0]["models"], json!(["my-model"]));
    assert_eq!(out["result"]["accounts"][0]["inFallbackList"], false);
}

#[test]
fn chat_history_is_project_scoped_paginated_and_redacted() {
    let h = Harness::new();
    let wf = h.open();
    dial(&wf, 75);
    let secret = ["gh", "p_", "Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4"].concat();
    let fake_home = format!("/{}/bob", "Users");

    // Seed chat messages in two projects via real orc.chat turns.
    for msg in [
        "First message in proj-a",
        &format!(
            "Second message in proj-a with secret {secret} at {fake_home}/private and /var/run/secret.sock in src/app.rs \u{202E}\x07"
        ),
        "Third message in proj-a",
    ] {
        h.chat.push(ChatReply {
            models: Default::default(),
            text: format!("Reply to: {msg}"),
            tool_calls: Vec::new(),
            provider_instance_id: Some("scripted".into()),
            output_tokens: 5,
        });
        wf.orc_chat(json!({"text": msg, "project_id": "proj-a"}), "local:test")
            .unwrap();
    }
    // Insert internal non-conversational chat rows (start.proposal & tool.result) that MUST
    // NEVER appear in chat.history.
    {
        let conn =
            rusqlite::Connection::open(h.base.join("state/workflows/workflows.sqlite")).unwrap();
        let now = "2026-12-04T12:00:00Z";
        let proposal_body = serde_json::json!({
            "repo_path": format!("{fake_home}/desktop-only-repo"),
            "commands": ["rm -rf /tmp/internal"],
        })
        .to_string();
        conn.execute(
            "INSERT INTO orc_messages (message_id, channel, direction, project_id, kind, body, state, created_at)
             VALUES ('prop-1', 'chat', 'outbound', 'proj-a', 'start.proposal', ?1, 'recorded', ?2),
                    ('tool-1', 'chat', 'outbound', 'proj-a', 'tool.result',
                     '{\"tool\":\"issue.read\",\"status\":\"completed\"}', 'recorded', ?2)",
            rusqlite::params![proposal_body, now],
        )
        .unwrap();
    }
    h.chat.push(ChatReply {
        models: Default::default(),
        text: "Reply in proj-b".into(),
        tool_calls: Vec::new(),
        provider_instance_id: Some("scripted".into()),
        output_tokens: 5,
    });
    wf.orc_chat(
        json!({"text": "CONFIDENTIAL_PROJ_B_CHAT", "project_id": "proj-b"}),
        "local:test",
    )
    .unwrap();

    // Agent in proj-a reads newest-first page of 2 messages.
    let page1 = wf
        .builtin_tool_call(&agent("proj-a"), "chat.history", json!({"limit": 2}))
        .unwrap();
    assert_eq!(page1["status"], "completed", "{page1}");
    assert_eq!(page1["result"]["project_id"], "proj-a");
    let msgs1 = page1["result"]["messages"].as_array().unwrap();
    assert_eq!(msgs1.len(), 2);
    let seq0 = msgs1[0]["seq"].as_i64().unwrap();
    let seq1 = msgs1[1]["seq"].as_i64().unwrap();
    assert!(seq0 > seq1, "ordered newest-first");
    let next_cursor = page1["result"]["next_before_seq"]
        .as_i64()
        .expect("more pages exist");
    assert_eq!(next_cursor, seq1);

    // Page 2 using before_seq returns strictly older proj-a messages and redacts secrets.
    let page2 = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "chat.history",
            json!({"before_seq": next_cursor, "limit": 10}),
        )
        .unwrap();
    assert_eq!(page2["status"], "completed");
    let msgs2 = page2["result"]["messages"].as_array().unwrap();
    assert!(msgs2.len() >= 4);
    assert!(msgs2
        .iter()
        .all(|m| m["seq"].as_i64().unwrap() < next_cursor));
    assert!(page2["result"]["next_before_seq"].is_null());

    let combined = format!("{page1}{page2}");
    assert!(!combined.contains("CONFIDENTIAL_PROJ_B_CHAT"));
    assert!(!combined.contains(&secret), "secret leaked in chat.history");
    assert!(combined.contains("[REDACTED]"), "redacted marker missing");
    assert!(
        !combined.contains(&fake_home),
        "personal home path leaked in chat.history"
    );
    assert!(
        !combined.contains("/var/run/secret.sock"),
        "local absolute path leaked in chat.history"
    );
    assert!(
        combined.contains("src/app.rs"),
        "relative repo path must remain intact in chat.history"
    );
    assert!(
        !combined.contains('\u{202E}') && !combined.contains('\x07'),
        "control or BiDi characters leaked in chat.history"
    );
    assert!(
        !combined.contains("desktop-only-repo") && !combined.contains("start.proposal"),
        "internal start.proposal row must be excluded from chat.history"
    );
    assert!(
        !combined.contains("tool.result"),
        "internal tool.result row must be excluded from chat.history"
    );

    // Passing project_id or out-of-range limit is rejected.
    assert!(wf
        .builtin_tool_call(
            &agent("proj-a"),
            "chat.history",
            json!({"project_id": "proj-b"})
        )
        .is_err());
    assert!(wf
        .builtin_tool_call(&agent("proj-a"), "chat.history", json!({"limit": 0}))
        .is_err());
    assert!(wf
        .builtin_tool_call(&agent("proj-a"), "chat.history", json!({"limit": 101}))
        .is_err());

    // Orchestrator sees chat.history and thread.history in orc.tools.
    let tools = wf.orc_tools().unwrap();
    let tool_list = tools["tools"].as_array().unwrap();
    assert!(tool_list
        .iter()
        .any(|t| t["name"] == "chat.history" && t["action_key"] == "tool:chat.history"));
    assert!(tool_list
        .iter()
        .any(|t| t["name"] == "thread.history" && t["action_key"] == "tool:thread.history"));
}

#[test]
fn thread_history_uses_source_port_enforces_project_scope_and_supports_predecessor() {
    #[derive(Debug)]
    struct StubHistory;
    impl tamma_workflows::tools::ThreadHistorySource for StubHistory {
        fn thread_history(
            &self,
            query: &tamma_workflows::tools::ThreadHistoryQuery,
        ) -> tamma_workflows::Result<Value> {
            if query.thread_id.as_deref() == Some("th-other-proj") {
                return Err(tamma_workflows::WorkflowError::new(
                    tamma_core::ErrorCode::InvalidRequest,
                    "cannot read threads from another project",
                ));
            }
            let resolved = if query.predecessor || query.thread_id.is_none() {
                "th-parent"
            } else {
                query.thread_id.as_deref().unwrap_or("th-sub")
            };
            Ok(json!({
                "project_id": query.project_id,
                "found": true,
                "thread": {
                    "thread_id": resolved,
                    "parent_thread_id": if resolved == "th-sub" { json!("th-parent") } else { Value::Null },
                    "role_id": "implementer",
                    "title": "Sub-agent task",
                    "work_state": "completed",
                    "provider_instance_id": "claude-1",
                    "model_id": "claude-sonnet-4",
                },
                "messages": [
                    {"ordinal": 2, "kind": "attempt", "output": "Implemented feature cleanly."},
                    {"ordinal": 1, "kind": "message", "body": "Please implement X."},
                ],
                "next_before_ordinal": Value::Null,
            }))
        }
    }

    let h = Harness::new();
    let wf = h.open();
    dial(&wf, 75);
    wf.set_thread_history_source(Arc::new(StubHistory));

    // Orchestrator reads a sub-agent's full transcript in its own project.
    let sub = wf
        .builtin_tool_call(
            &tamma("proj-a"),
            "thread.history",
            json!({"thread_id": "th-sub"}),
        )
        .unwrap();
    assert_eq!(sub["status"], "completed", "{sub}");
    assert_eq!(sub["result"]["thread"]["thread_id"], "th-sub");
    assert_eq!(sub["result"]["messages"].as_array().unwrap().len(), 2);

    // Agent omits thread_id to read its predecessor/parent thread.
    let pred = wf
        .builtin_tool_call(&agent("proj-a"), "thread.history", json!({}))
        .unwrap();
    assert_eq!(pred["status"], "completed", "{pred}");
    assert_eq!(pred["result"]["thread"]["thread_id"], "th-parent");

    // Cross-project thread_id is rejected.
    let err = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "thread.history",
            json!({"thread_id": "th-other-proj"}),
        )
        .unwrap_err();
    assert!(err.message.contains("another project"), "{}", err.message);

    // Cross-project workflow_id is rejected before querying lineage.
    let other_wf = wf
        .workflow_start(
            json!({"definition_id": "adl.plan", "project_id": "proj-b", "issue_id": "ISS-B"}),
            "local:test",
        )
        .unwrap()["workflow_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let wf_err = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "thread.history",
            json!({"workflow_id": other_wf}),
        )
        .unwrap_err();
    assert!(
        wf_err.message.contains("does not belong to this project"),
        "{}",
        wf_err.message
    );
}

#[test]
fn provider_lineage_in_thread_history_enforces_project_ownership_and_withholds_legacy() {
    use tamma_providers::{drivers::ScriptedFactory, AmbientEnv, HubConfig, ProviderHub};

    let h = Harness::new();
    let mut cfg = h.config();
    let factory = ScriptedFactory::new();
    let mut hub_cfg = HubConfig::new(h.base.join("providers"));
    hub_cfg.factory = factory.clone();
    hub_cfg.ambient = AmbientEnv::Fixed(Vec::new());
    let hub = Arc::new(
        ProviderHub::open(hub_cfg, Arc::new(|_| {}), cfg.ports.agent_pids.clone()).unwrap(),
    );
    hub.register(
        serde_json::from_value(json!({
            "instance_id": "acct-1",
            "driver": "acpRegistry:kimi-code",
            "models": ["m1"],
            "account_home": "isolated",
        }))
        .unwrap(),
    )
    .unwrap();
    hub.set_chain(
        serde_json::from_value(json!({
            "chain": {
                "id": "developer",
                "scope": {"role": "developer"},
                "entries": [{"instance_id": "acct-1", "model": "m1"}],
            }
        }))
        .unwrap(),
    )
    .unwrap();
    hub.set_chain(
        serde_json::from_value(json!({
            "chain": {
                "id": "reviewer",
                "scope": {"role": "reviewer"},
                "entries": [{"instance_id": "acct-1", "model": "m1"}],
            }
        }))
        .unwrap(),
    )
    .unwrap();
    // Run a turn owned by proj-a, a turn owned by proj-b, and a legacy turn with no project_id.
    hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "th-own-a",
            "project_id": "proj-a",
            "role": "developer",
            "input": "hello proj-a",
        }))
        .unwrap(),
    )
    .unwrap();
    hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "th-own-b",
            "project_id": "proj-b",
            "role": "developer",
            "input": "SECRET_LINEAGE_B",
        }))
        .unwrap(),
    )
    .unwrap();
    hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "th-legacy-none",
            "role": "developer",
            "input": "LEGACY_UNOWNED_LINEAGE",
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(hub.lineage_for_project("proj-a", "th-own-a").is_some());
    assert!(hub.lineage_for_project("proj-a", "th-own-b").is_none());
    assert!(
        hub.lineage_for_project("proj-a", "th-legacy-none")
            .is_none(),
        "legacy lineage without project_id must be withheld"
    );

    // Cross-project write to an existing lineage MUST be refused BEFORE provider dispatch
    // and never overwrite ownership.
    let turns_before_cross = factory.account("acct-1").counters().turns;
    let cross_write = hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "th-own-a",
            "project_id": "proj-b",
            "role": "developer",
            "input": "cross-project write attempt",
        }))
        .unwrap(),
    );
    assert!(
        cross_write.is_err(),
        "writing to another project's lineage must fail"
    );
    assert_eq!(
        factory.account("acct-1").counters().turns,
        turns_before_cross,
        "cross-project turn must fail before dispatching to the provider"
    );
    assert!(hub.lineage_for_project("proj-a", "th-own-a").is_some());
    assert!(hub.lineage_for_project("proj-b", "th-own-a").is_none());

    // Cross-project `#review` lineage write MUST also fail BEFORE provider dispatch.
    hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "th-rev-own",
            "project_id": "proj-a",
            "role": "reviewer",
            "review_authors": ["acct-1"],
            "input": "review for proj-a",
        }))
        .unwrap(),
    )
    .unwrap();
    assert!(hub
        .lineage_for_project("proj-a", "th-rev-own#review")
        .is_some());
    let turns_before_cross_review = factory.account("acct-1").counters().turns;
    let cross_review = hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "th-rev-own",
            "project_id": "proj-b",
            "role": "reviewer",
            "review_authors": ["acct-1"],
            "input": "cross-project review attempt",
        }))
        .unwrap(),
    );
    assert!(
        cross_review.is_err(),
        "writing to another project's #review lineage must fail"
    );
    assert_eq!(
        factory.account("acct-1").counters().turns,
        turns_before_cross_review,
        "cross-project #review turn must fail before dispatching to the provider"
    );
    assert!(hub
        .lineage_for_project("proj-a", "th-rev-own#review")
        .is_some());
    assert!(hub
        .lineage_for_project("proj-b", "th-rev-own#review")
        .is_none());

    // Cross-project review turn MUST also fail before dispatch when another project owns
    // the primary lineage and `#review` does not exist yet.
    let turns_before_primary_rev = factory.account("acct-1").counters().turns;
    let cross_primary_rev = hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "th-own-a",
            "project_id": "proj-b",
            "role": "reviewer",
            "review_authors": ["acct-1"],
            "input": "cross-project review against primary-owned workflow",
        }))
        .unwrap(),
    );
    assert!(
        cross_primary_rev.is_err(),
        "reviewing another project's workflow must fail before dispatch even when #review is absent"
    );
    assert_eq!(
        factory.account("acct-1").counters().turns,
        turns_before_primary_rev,
        "cross-project review on primary-owned workflow must not dispatch"
    );
    assert!(hub
        .lineage_for_project("proj-b", "th-own-a#review")
        .is_none());

    // Writing with a project_id to a non-empty legacy unowned lineage isolates/resets it
    // instead of adopting unowned legacy history into the project.
    hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "th-legacy-reset",
            "role": "developer",
            "input": "LEGACY_BEFORE_RESET",
        }))
        .unwrap(),
    )
    .unwrap();
    let legacy_before = hub.lineage("th-legacy-reset").unwrap();
    assert_eq!(legacy_before.project_id, None);
    assert_eq!(legacy_before.runs.len(), 1);
    hub.run_turn(
        serde_json::from_value(json!({
            "workflow_id": "th-legacy-reset",
            "project_id": "proj-a",
            "role": "developer",
            "input": "NEW_PROJECT_TURN",
        }))
        .unwrap(),
    )
    .unwrap();
    let reset_lineage = hub
        .lineage_for_project("proj-a", "th-legacy-reset")
        .expect("reset lineage now belongs strictly to proj-a");
    assert_eq!(reset_lineage.runs.len(), 1);
    assert!(
        !serde_json::to_string(&reset_lineage)
            .unwrap()
            .contains("LEGACY_BEFORE_RESET"),
        "legacy unowned runs must not be adopted into proj-a"
    );

    cfg.ports.hub = Some(hub);
    let wf = Workflows::open(cfg, tamma_workflows::events::null_sink()).unwrap();
    h.seed_finished_tutorial();
    dial(&wf, 75);

    #[derive(Debug)]
    struct LineageStub;
    impl tamma_workflows::tools::ThreadHistorySource for LineageStub {
        fn thread_history(
            &self,
            query: &tamma_workflows::tools::ThreadHistoryQuery,
        ) -> tamma_workflows::Result<Value> {
            let tid = query.thread_id.as_deref().unwrap_or("th-own-a");
            Ok(json!({
                "project_id": query.project_id,
                "found": true,
                "thread": {"thread_id": tid},
                "messages": [],
                "next_before_ordinal": Value::Null,
            }))
        }
    }
    wf.set_thread_history_source(Arc::new(LineageStub));

    let own = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "thread.history",
            json!({"thread_id": "th-own-a"}),
        )
        .unwrap();
    assert_eq!(own["result"]["provider_lineage"]["workflow_id"], "th-own-a");

    let cross = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "thread.history",
            json!({"thread_id": "th-own-b"}),
        )
        .unwrap();
    assert!(cross["result"]["provider_lineage"].is_null());

    let legacy = wf
        .builtin_tool_call(
            &agent("proj-a"),
            "thread.history",
            json!({"thread_id": "th-legacy-none"}),
        )
        .unwrap();
    assert!(legacy["result"]["provider_lineage"].is_null());
}

#[test]
fn thread_history_from_orchestrator_with_workflow_id_passes_workflow_and_enforces_project_scope() {
    let h = Harness::new();
    let wf = h.open();
    h.seed_finished_tutorial();
    dial(&wf, 75);
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.issue-to-pr",
                "project_id": "proj-a",
                "title": "Check history",
                "dry_run": true,
            }),
            "local:test",
        )
        .unwrap();
    let wf_id = started["workflow_id"].as_str().unwrap().to_owned();

    #[derive(Debug)]
    struct CapturingHistory;
    impl tamma_workflows::tools::ThreadHistorySource for CapturingHistory {
        fn thread_history(
            &self,
            query: &tamma_workflows::tools::ThreadHistoryQuery,
        ) -> tamma_workflows::Result<Value> {
            assert_eq!(query.project_id, "proj-a");
            assert!(query.caller_thread_id.is_none());
            assert!(query.thread_id.is_none());
            assert!(query.workflow_id.is_some());
            Ok(json!({
                "project_id": query.project_id,
                "found": false,
                "reason": "no thread found for this workflow",
                "thread": Value::Null,
                "messages": [],
                "next_before_ordinal": Value::Null,
            }))
        }
    }
    wf.set_thread_history_source(Arc::new(CapturingHistory));

    // Orchestrator calling thread.history with workflow_id in its own project succeeds cleanly.
    let ok_call = wf
        .builtin_tool_call(
            &ToolCaller::Tamma {
                project_id: "proj-a".into(),
                orc_id: "orc-1".into(),
            },
            "thread.history",
            json!({"workflow_id": wf_id, "limit": 50}),
        )
        .unwrap();
    assert_eq!(ok_call["status"], "completed", "{ok_call}");
    assert_eq!(ok_call["result"]["found"], false, "{ok_call}");

    // Another project's Orchestrator cannot read proj-a's workflow history.
    let cross_project = wf.builtin_tool_call(
        &ToolCaller::Tamma {
            project_id: "proj-b".into(),
            orc_id: "orc-2".into(),
        },
        "thread.history",
        json!({"workflow_id": wf_id, "limit": 50}),
    );
    assert!(
        cross_project.is_err(),
        "cross-project workflow_id must be rejected: {cross_project:?}"
    );
}
