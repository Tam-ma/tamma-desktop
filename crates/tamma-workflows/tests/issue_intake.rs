//! Work on an issue: intake, the up-front automation verdict, progress on the issue, closing
//! only after the completion check says "done", and start-work triggers.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use common::Harness;
use serde_json::{json, Value};
use tamma_workflows::issues::{AlertItem, Issue, RecordingIssues, Tracker};
use tamma_workflows::tools::ToolCaller;
use tamma_workflows::Workflows;

const P: &str = "proj-a";
const BODY_CANARY: &str = "CANARY_INTAKE_BODY";

fn clear_issue(reference: &str, labels: &[&str]) -> Issue {
    Issue {
        tracker: Tracker::Github,
        reference: reference.into(),
        title: "Saving an empty file crashes".into(),
        body: format!(
            "Open an empty file and press save. Expected: the file is saved without an error. {BODY_CANARY}"
        ),
        state: "open".into(),
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        comments: vec![],
        linked_prs: vec![],
        url: String::new(),
        updated_at: "2026-11-30T10:00:00Z".into(),
        parent: None,
        children: vec![],
        triaging: false,
        blocked: false,
        source_alert: None,
    }
}

fn vague_issue(reference: &str) -> Issue {
    Issue {
        body: "It breaks.".into(),
        ..clear_issue(reference, &[])
    }
}

struct Fx {
    h: Harness,
    wf: Workflows,
    issues: Arc<RecordingIssues>,
    _repo: PathBuf,
}

fn fx(dial: u8) -> Fx {
    let (h, repo) = Harness::new().with_git();
    // The project's own GitHub repository.
    common::git(
        &repo,
        &["remote", "add", "origin", "https://github.com/acme/app.git"],
    );
    let wf = h.open();
    let folder = repo.clone();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    let issues = RecordingIssues::new();
    wf.set_issue_tracker(issues.clone());
    wf.governance_dial_set(json!({"value": dial}), "local:test")
        .unwrap();
    Fx {
        h,
        wf,
        issues,
        _repo: repo,
    }
}

fn person() -> ToolCaller {
    ToolCaller::Person {
        project_id: P.into(),
        principal: "local-uid:1".into(),
        confirmed: true,
    }
}

fn tamma() -> ToolCaller {
    ToolCaller::Tamma {
        project_id: P.into(),
        orc_id: "orc-test".into(),
    }
}

fn agent() -> ToolCaller {
    ToolCaller::Agent {
        project_id: P.into(),
        thread_id: "thread-1".into(),
    }
}

fn work(f: &Fx, caller: &ToolCaller, issue: &str) -> Value {
    let out =
        f.wf.builtin_tool_call(caller, "issue.work", json!({"issue": issue}))
            .unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    out["result"].clone()
}

fn chat(f: &Fx) -> Vec<String> {
    f.h.events_of("ORC.MESSAGE.APPENDED")
        .iter()
        .filter(|p| p["projectId"] == P)
        .map(|p| p["text"].as_str().unwrap().to_owned())
        .collect()
}

fn comments(f: &Fx) -> Vec<String> {
    f.issues
        .updates()
        .iter()
        .filter_map(|u| u.change.comment.clone())
        .collect()
}

fn workflows(f: &Fx) -> i64 {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.query_row("SELECT COUNT(*) FROM workflows", [], |r| r.get(0))
        .unwrap()
}

/// Sets one action's level (`min`) or turns it off, keeping the rest of the policy.
fn set_action(f: &Fx, key: &str, min: Option<u8>, enabled: Option<bool>) {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let body: String = conn
        .query_row("SELECT body FROM policy WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    let mut policy: tamma_workflows::governance::AutonomyPolicy =
        serde_json::from_str(&body).unwrap();
    policy.action_assignments.retain(|a| a.action_key != key);
    policy
        .action_assignments
        .push(tamma_workflows::governance::ActionAssignment {
            action_key: key.into(),
            min_autonomy: min,
            enabled,
        });
    conn.execute(
        "UPDATE policy SET body = ?1 WHERE id = 1",
        [serde_json::to_string(&policy).unwrap()],
    )
    .unwrap();
}

fn close_by(f: &Fx, caller: &ToolCaller, issue: &str) -> tamma_workflows::Result<Value> {
    f.wf.builtin_tool_call(
        caller,
        "issue.update",
        json!({"issue": issue, "state": "closed"}),
    )
}

/// Records the triggers the runtime hands to the host.
fn waker(f: &Fx) -> Arc<Mutex<Vec<String>>> {
    let woken: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = woken.clone();
    f.wf.set_waker(Arc::new(move |_: String, m: String| {
        sink.lock().unwrap().push(m)
    }));
    woken
}

/// Runs the recorded triggers the way the host does (one background call each).
fn run_wakes(f: &Fx, woken: &Arc<Mutex<Vec<String>>>) {
    let pending: Vec<String> = woken.lock().unwrap().drain(..).collect();
    for m in pending {
        f.wf.orc_wake(P, &m).unwrap();
    }
}

/// Records a completion verdict on a run, as the completion check does when the run completes.
fn record_check(f: &Fx, workflow_id: &str, verdict: &str) {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.execute(
        "UPDATE workflows SET outputs = json_set(outputs, '$.completion_check', json(?2))
         WHERE workflow_id = ?1",
        rusqlite::params![workflow_id, json!({"verdict": verdict}).to_string()],
    )
    .unwrap();
}

fn check(f: &Fx, workflow_id: &str, verdict: &str) -> tamma_workflows::Result<Value> {
    record_check(f, workflow_id, verdict);
    f.wf.intake_completion_checked(workflow_id)
}

fn set_run_status(f: &Fx, workflow_id: &str, status: &str) {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.execute(
        "UPDATE workflows SET status = ?2 WHERE workflow_id = ?1",
        rusqlite::params![workflow_id, status],
    )
    .unwrap();
}

#[test]
fn work_on_an_issue_from_chat_end_to_end() {
    // Dial 40: Research (35) auto-runs; Plan (45) pauses and posting on the issue (60) waits.
    let f = fx(40);
    f.issues.add(clear_issue("acme/app#12", &["bug"]));
    let message =
        json!({"text": "work on issue #12", "project_id": P, "command_id": "cmd-chat-12"});
    let out =
        f.wf.orc_project_chat_from(message.clone(), "local-uid:1", None, true)
            .unwrap();
    assert!(f.h.chat.calls().is_empty(), "intake needs no model turn");
    let intake = &out["intake"]["result"];
    assert_eq!(intake["state"], "running", "{out}");
    assert_eq!(intake["verdict"], "automatic_with_pauses");
    // The reply carries the verdict, like any chat reply.
    assert_eq!(out["reply"], intake["headline"]);
    assert!(out["orc"].is_object());
    // A retried message replays the same answer and starts nothing new.
    let again =
        f.wf.orc_project_chat_from(message, "local-uid:1", None, true)
            .unwrap();
    assert_eq!(again["replayed"], true);
    assert_eq!(again["intake"], out["intake"]);
    assert_eq!(workflows(&f), 1);

    // 1-2. Resolved and read in full through the governed tool.
    assert_eq!(f.issues.reads(), vec![(P.to_owned(), "#12".to_owned())]);

    // 3. The verdict, in chat and on the issue, naming steps by role.
    let headline = intake["headline"].as_str().unwrap();
    assert!(
        headline.starts_with("Automatic with pauses at: Plan (planner)"),
        "{headline}"
    );
    let said = chat(&f);
    let verdict_message = said.iter().find(|t| t.contains(headline)).unwrap();
    assert!(verdict_message.contains("Research (researcher)"));
    // Asking for the work is not an OK to post on the issue: at this level that waits.
    assert!(
        verdict_message.contains("Posting this on the issue needs your OK"),
        "{verdict_message}"
    );
    let posted = comments(&f);
    assert!(posted.is_empty(), "{posted:?}");
    for t in chat(&f).iter().chain(posted.iter()) {
        assert!(!t.to_lowercase().contains("orchestrator"));
        assert!(
            !t.contains("claude") && !t.contains("codex"),
            "roles, never providers: {t}"
        );
    }

    // 4. The flow started for this issue and project.
    let wf_id = intake["workflow_id"].as_str().unwrap().to_owned();
    let st = common::status(&f.wf, &wf_id);
    assert_eq!(st["definition_id"], "adl.issue-to-pr");
    assert_eq!(st["project_id"], P);
    // The issue text reaches the flow's agents only fenced as untrusted data; the run's
    // title names the issue, not its (untrusted) title.
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let params: String = conn
        .query_row(
            "SELECT params FROM workflows WHERE workflow_id = ?1",
            [&wf_id],
            |r| r.get(0),
        )
        .unwrap();
    let params: Value = serde_json::from_str(&params).unwrap();
    assert_eq!(params["title"], "Work on #12");
    let brief = params["brief"].as_str().unwrap();
    assert!(brief.starts_with(tamma_workflows::issues::UNTRUSTED_NOTE));
    let fenced = brief.split("<untrusted_issue_data>\n").nth(1).unwrap();
    assert!(fenced.contains(BODY_CANARY));

    // Events stay metadata-only.
    let verdicts = f.h.events_of("ORC.INTAKE.VERDICT");
    assert_eq!(verdicts.len(), 1);
    assert_eq!(verdicts[0]["verdict"], "automatic_with_pauses");
    for ty in [
        "ORC.INTAKE.VERDICT",
        "ORC.INTAKE.UPDATED",
        tamma_workflows::decision::DECISION_MADE_EVENT,
    ] {
        for e in f.h.events_of(ty) {
            assert!(!e.to_string().contains(BODY_CANARY), "{ty}: {e}");
        }
    }

    // 5. Progress: a waiting run and a finished run are reported once each.
    set_run_status(&f, &wf_id, "waiting");
    f.wf.intake_tick().unwrap();
    f.wf.intake_tick().unwrap();
    assert_eq!(
        chat(&f)
            .iter()
            .filter(|t| t.contains("waiting for your decision"))
            .count(),
        1
    );
    set_run_status(&f, &wf_id, "completed");
    f.wf.intake_tick().unwrap();
    assert!(chat(&f)
        .iter()
        .any(|t| t.contains("will close the issue once the completion check confirms")));

    // 6. Finished is not done: the issue stays open until the completion check says so.
    assert_eq!(f.issues.issue("acme/app#12").unwrap().state, "open");
    f.wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    // The run's completion check lands with "all_done"; the ticker applies it once.
    record_check(&f, &wf_id, "all_done");
    let tick = f.wf.intake_tick().unwrap();
    assert_eq!(tick["checked"][0]["closed"], true, "{tick}");
    assert_eq!(tick["checked"][0]["state"], "closed");
    assert_eq!(f.issues.issue("acme/app#12").unwrap().state, "closed");
    let again = f.wf.intake_tick().unwrap();
    assert_eq!(again["checked"], json!([]));
}

#[test]
fn a_clear_issue_at_the_maximum_level_is_fully_automatic() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#3", &[]));
    let r = work(&f, &tamma(), "acme/app#3");
    assert_eq!(r["verdict"], "fully_automatic");
    assert_eq!(r["headline"], "Fully automatic");
    assert_eq!(r["state"], "running");
    assert_eq!(r["comment"], "completed");
    assert!(comments(&f)[0].contains("**Fully automatic**"));
    assert_eq!(workflows(&f), 1);
}

#[test]
fn an_unclear_issue_needs_you_first_and_starts_nothing() {
    let f = fx(100);
    f.issues.add(vague_issue("acme/app#4"));
    let r = work(&f, &tamma(), "acme/app#4");
    assert_eq!(r["verdict"], "needs_you_first");
    assert!(r["headline"]
        .as_str()
        .unwrap()
        .starts_with("Needs you first: "));
    assert!(r["questions"][0]
        .as_str()
        .unwrap()
        .contains("how will we know it works"));
    assert_eq!(workflows(&f), 0, "nothing starts before the person answers");
    assert!(comments(&f)[0].contains("Needs you first"));
    assert!(chat(&f).iter().any(|t| t.contains("Needs you first")));

    // Once the issue is clarified, asking again re-runs the verdict and starts the work.
    let fresh = RecordingIssues::new();
    fresh.add(clear_issue("acme/app#4", &[]));
    f.wf.set_issue_tracker(fresh);
    let again = work(&f, &tamma(), "acme/app#4");
    assert_eq!(again["verdict"], "fully_automatic");
    assert_eq!(workflows(&f), 1);
}

#[test]
fn the_automation_level_or_a_risky_label_can_require_the_person_first() {
    // A clear issue, but at a low level (30 < doc.accept.findings 35) the very first step waits.
    let f = fx(30);
    f.issues.add(clear_issue("acme/app#5", &[]));
    let r = work(&f, &person(), "acme/app#5");
    assert_eq!(r["verdict"], "needs_you_first");
    assert!(r["headline"]
        .as_str()
        .unwrap()
        .contains("May Tamma go ahead with \"Research (researcher)\""));
    assert_eq!(workflows(&f), 0);

    // A security issue always goes to the person first, whatever the level.
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#6", &["security"]));
    let r = work(&f, &tamma(), "acme/app#6");
    assert_eq!(r["verdict"], "needs_you_first");
    assert!(r["headline"].as_str().unwrap().contains("\"security\""));
    assert_eq!(workflows(&f), 0);
}

#[test]
fn a_persons_blocked_label_holds_back_only_an_issue_tamma_has_not_triaged() {
    // Triaged as ready by Tamma: a person's `blocked` label is a hint, and work starts.
    let f = fx(100);
    f.issues.add(clear_issue(
        "acme/app#30",
        &["tamma:ui-bug", "blocked", "tamma:auto"],
    ));
    let r = work(&f, &tamma(), "acme/app#30");
    assert_eq!(r["verdict"], "fully_automatic", "{r}");
    assert_eq!(workflows(&f), 1);

    // Not triaged yet: the same label is a fair moment to ask the person.
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#31", &["blocked"]));
    let r = work(&f, &tamma(), "acme/app#31");
    assert_eq!(r["verdict"], "needs_you_first", "{r}");
    assert!(r["questions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|q| q.as_str().unwrap().contains("labelled \"blocked\"")));
    assert_eq!(workflows(&f), 0);

    // Triaged, but the tracker says another issue blocks it: nothing starts.
    let f = fx(100);
    f.issues.add(Issue {
        blocked: true,
        ..clear_issue("acme/app#32", &["tamma:ui-bug", "tamma:auto"])
    });
    let r = work(&f, &tamma(), "acme/app#32");
    assert_eq!(r["verdict"], "needs_you_first", "{r}");
    assert!(r["questions"].as_array().unwrap().iter().any(|q| q
        .as_str()
        .unwrap()
        .contains("Another issue blocks this one")));
    assert_eq!(workflows(&f), 0);
}

#[test]
fn taking_on_an_issue_is_itself_governed() {
    // Dial 20 < workflow.start (25) so taking on an issue asks the person first.
    let f = fx(20);
    f.issues.add(clear_issue("acme/app#7", &[]));
    let out =
        f.wf.builtin_tool_call(&tamma(), "issue.work", json!({"issue": "acme/app#7"}))
            .unwrap();
    assert_eq!(out["status"], "needs_you");
    assert_eq!(out["action_id"], "tool:issue.work");
    assert!(f.issues.reads().is_empty(), "nothing read before the OK");
    assert_eq!(workflows(&f), 0);

    // From chat without a verified Desktop session, the same gate applies.
    let reply =
        f.wf.orc_project_chat_from(
            json!({"text": "work on acme/app#7", "project_id": P}),
            "local-uid:1",
            None,
            false,
        )
        .unwrap();
    assert!(reply["reply"].as_str().unwrap().contains("needs your OK"));
    assert_eq!(workflows(&f), 0);
}

#[test]
fn an_issue_is_never_closed_without_done() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#8", &[]));
    let close = |caller: &ToolCaller| {
        f.wf.builtin_tool_call(
            caller,
            "issue.update",
            json!({"issue": "acme/app#8", "state": "closed"}),
        )
    };
    // No intake yet: neither Tamma nor an agent may close it.
    for caller in [tamma(), agent()] {
        let e = close(&caller).unwrap_err();
        assert!(e.message.contains("completion check"), "{}", e.message);
    }
    let r = work(&f, &tamma(), "acme/app#8");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    // Running, and even finished, is not done.
    assert!(close(&tamma()).is_err());
    set_run_status(&f, &wf_id, "completed");
    f.wf.intake_tick().unwrap();
    assert!(close(&agent()).is_err());
    // The completion check says "not done": still open, with a note.
    check(&f, &wf_id, "not_finished").unwrap();
    assert!(close(&tamma()).is_err());
    assert_eq!(f.issues.issue("acme/app#8").unwrap().state, "open");
    assert!(comments(&f).iter().any(|c| c.contains("stays open")));
    // A person at Tamma Desktop can always close it themselves.
    let out = close(&person()).unwrap();
    assert_eq!(out["status"], "completed");
    assert_eq!(f.issues.issue("acme/app#8").unwrap().state, "closed");
}

#[test]
fn done_permits_one_close_of_that_issue_however_it_is_named() {
    // Below tracker.issue.update (60), Tamma's close waits for the person, so "done" stays pending.
    let f = fx(55);
    f.issues.add(clear_issue("acme/app#10", &[]));
    let r = work(&f, &person(), "#10");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    set_run_status(&f, &wf_id, "completed");
    f.wf.intake_tick().unwrap();
    let checked = check(&f, &wf_id, "all_done").unwrap();
    assert_eq!(
        checked["closed"], false,
        "closing needs the person's OK at 55"
    );
    assert_eq!(f.issues.issue("acme/app#10").unwrap().state, "open");

    // The same issue under another name is still the issue the check said is done.
    f.wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    let out = close_by(&f, &agent(), "acme/app#10").unwrap();
    assert_eq!(out["status"], "completed", "{out}");
    assert_eq!(f.issues.issue("acme/app#10").unwrap().state, "closed");
    // That close used it up: a reopened issue is not closed again without a new check.
    let e = close_by(&f, &tamma(), "#10").unwrap_err();
    assert!(e.message.contains("completion check"), "{}", e.message);
}

#[test]
fn a_new_intake_clears_an_earlier_done() {
    let f = fx(55);
    f.issues.add(clear_issue("acme/app#11", &[]));
    let first = work(&f, &person(), "#11");
    let old = first["workflow_id"].as_str().unwrap().to_owned();
    set_run_status(&f, &old, "completed");
    f.wf.intake_tick().unwrap();
    check(&f, &old, "all_done").unwrap();

    // Asked again (under its full name): a new attempt starts and the earlier "done" is gone.
    let again = work(&f, &person(), "acme/app#11");
    assert_eq!(again["state"], "running", "{again}");
    assert_ne!(again["workflow_id"], first["workflow_id"]);
    assert_eq!(workflows(&f), 2);
    f.wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    assert!(close_by(&f, &tamma(), "#11").is_err());
    // The earlier run's check no longer speaks for the issue.
    assert!(check(&f, &old, "all_done").is_err());
    assert_eq!(f.issues.issue("acme/app#11").unwrap().state, "open");
}

#[test]
fn starting_work_follows_the_same_gate_as_any_flow_start() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#13", &[]));
    f.issues.add(clear_issue("acme/app#14", &[]));
    f.issues.add(clear_issue("acme/app#15", &[]));
    // Starting a flow (`platform-task:workflow.control` -> v2 `workflow.start`) always needs
    // the person: Tamma asks instead of starting (and `tool:issue.work` shares `workflow.start`).
    set_action(&f, "platform-task:workflow.control", Some(101), None);
    let out =
        f.wf.builtin_tool_call(&tamma(), "issue.work", json!({"issue": "#13"}))
            .unwrap();
    assert_eq!(out["status"], "needs_you", "{out}");
    assert_eq!(workflows(&f), 0);
    // A person asking at Tamma Desktop is that OK.
    let r = work(&f, &person(), "#14");
    assert_eq!(r["state"], "running", "{r}");
    assert_eq!(workflows(&f), 1);
    // Turned off: nobody starts work through intake.
    set_action(&f, "platform-task:workflow.control", None, Some(false));
    let out =
        f.wf.builtin_tool_call(&person(), "issue.work", json!({"issue": "#15"}))
            .unwrap();
    assert_eq!(out["status"], "denied", "{out}");
    assert_eq!(workflows(&f), 1);
}

#[test]
fn asking_again_while_work_runs_starts_nothing_new() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#9", &[]));
    let first = work(&f, &tamma(), "acme/app#9");
    let again = work(&f, &tamma(), "acme/app#9");
    assert_eq!(again["state"], "running");
    assert_eq!(again["workflow_id"], first["workflow_id"]);
    assert_eq!(workflows(&f), 1);
    assert_eq!(f.h.events_of("ORC.INTAKE.VERDICT").len(), 1);
}

#[test]
fn a_start_work_watcher_takes_on_matching_issues_through_the_same_verdict() {
    let f = fx(100);
    let woken = waker(&f);
    f.issues.add(clear_issue("acme/app#21", &["tamma"]));
    f.issues.add(vague_issue("acme/app#22"));
    // Only the person sets up a watcher that starts work, even at the maximum level.
    let args =
        json!({"labels": "tamma", "repo": "acme/app", "start_work": true, "interval_minutes": 5});
    for caller in [tamma(), agent()] {
        let w =
            f.wf.builtin_tool_call(&caller, "watch.alert", args.clone())
                .unwrap();
        assert_eq!(w["status"], "denied", "{w}");
    }
    let w =
        f.wf.builtin_tool_call(&person(), "watch.alert", args)
            .unwrap();
    assert_eq!(w["status"], "completed", "{w}");
    // Baseline: nothing matched yet.
    f.issues.push_search(vec![]);
    f.wf.watch_tick().unwrap();
    assert_eq!(workflows(&f), 0);
    // Two issues appear with the label.
    let found = |at: &str| {
        vec![
            AlertItem {
                key: "#21".into(),
                updated_at: at.into(),
                labels: vec!["tamma".into()],
            },
            AlertItem {
                key: "#22".into(),
                updated_at: at.into(),
                labels: vec!["tamma".into()],
            },
        ]
    };
    f.issues.push_search(found("t1"));
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    // The ticker only records the trigger; the host runs it in the background.
    assert_eq!(workflows(&f), 0);
    run_wakes(&f, &woken);
    assert!(f.h.chat.calls().is_empty(), "intake, not a model turn");
    // The clear one started; the vague one waits for answers.
    assert_eq!(workflows(&f), 1);
    let verdicts = f.h.events_of("ORC.INTAKE.VERDICT");
    let kinds: Vec<&str> = verdicts
        .iter()
        .map(|v| v["verdict"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, vec!["fully_automatic", "needs_you_first"]);
    assert!(verdicts.iter().all(|v| v["origin"] == "tamma"));
    let posted = comments(&f).len();
    assert_eq!(posted, 2, "one verdict comment each");

    // Tamma's own comments moved both issues' last-updated times. That is not news: no new
    // round of intake, no new comments, however often the watcher polls.
    for round in 2..5 {
        f.issues.push_search(found(&format!("t{round}")));
        f.h.clock.advance(6 * 60_000);
        f.wf.watch_tick().unwrap();
        run_wakes(&f, &woken);
    }
    assert_eq!(f.h.events_of("ORC.INTAKE.VERDICT").len(), 2);
    assert_eq!(comments(&f).len(), posted);
    assert_eq!(workflows(&f), 1);

    // Below workflow.start (25) the trigger itself asks the person.
    let f = fx(20);
    let woken = waker(&f);
    f.issues.add(clear_issue("acme/app#31", &["tamma"]));
    // A person sets up the watcher; taking on issues still needs their OK each time.
    let w = f
        .wf
        .builtin_tool_call(
            &person(),
            "watch.alert",
            json!({"labels": "tamma", "repo": "acme/app", "start_work": true, "interval_minutes": 5}),
        )
        .unwrap();
    assert_eq!(w["status"], "completed");
    f.issues.push_search(vec![]);
    f.wf.watch_tick().unwrap();
    f.issues.push_search(vec![AlertItem {
        key: "#31".into(),
        updated_at: "t1".into(),
        labels: vec![],
    }]);
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    run_wakes(&f, &woken);
    assert_eq!(workflows(&f), 0);
    assert!(chat(&f)
        .iter()
        .any(|t| t.contains("found #31") && t.contains("needs your OK")));
}

#[test]
fn start_work_applies_to_issue_watchers_only() {
    let f = fx(100);
    let e =
        f.wf.builtin_tool_call(
            &tamma(),
            "watch.alert",
            json!({"source": "security_alerts", "start_work": true}),
        )
        .unwrap_err();
    assert!(e.message.contains("issue watchers only"));
    // Without a label filter every new issue anyone files would start work.
    let e =
        f.wf.builtin_tool_call(
            &person(),
            "watch.alert",
            json!({"repo": "acme/app", "start_work": true}),
        )
        .unwrap_err();
    assert!(e.message.contains("at least one label"), "{}", e.message);
}

fn sql(f: &Fx, statement: &str) {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.execute(statement, []).unwrap();
}

fn intake_state(f: &Fx, issue: &str) -> String {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.query_row(
        "SELECT state FROM intakes WHERE project_id = ?1 AND issue = ?2",
        [P, issue],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn another_repository_is_refused_not_mistaken_for_the_projects_own() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#7", &[]));
    // Tamma takes on only its own project's issues: another project's work goes through
    // that project's own thread.
    let out =
        f.wf.builtin_tool_call(&tamma(), "issue.work", json!({"issue": "other/secret#7"}))
            .unwrap();
    assert_eq!(out["status"], "denied", "{out}");
    assert!(out["reason"]
        .as_str()
        .unwrap()
        .starts_with("outside-project"));
    // A person may: the tracker is asked about the repository as named.
    let e =
        f.wf.builtin_tool_call(&person(), "issue.work", json!({"issue": "other/secret#7"}))
            .unwrap_err();
    assert!(e.message.contains("not found"), "{}", e.message);
    // Nothing touched #7.
    assert_eq!(
        f.issues.reads(),
        vec![(P.to_owned(), "other/secret#7".to_owned())]
    );
    assert!(f.issues.updates().is_empty());
    assert_eq!(workflows(&f), 0);
    assert!(f.h.events_of("ORC.INTAKE.VERDICT").is_empty());
}

#[test]
fn agents_cannot_take_on_issues() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#7", &[]));
    let out =
        f.wf.builtin_tool_call(&agent(), "issue.work", json!({"issue": "#7"}))
            .unwrap();
    assert_eq!(out["status"], "denied", "{out}");
    assert!(f.issues.reads().is_empty());
    assert_eq!(workflows(&f), 0);
}

#[test]
fn the_completion_check_applies_once_and_only_to_a_finished_current_run() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#41", &[]));
    let r = work(&f, &tamma(), "#41");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    // Still running: a verdict is not applied before the run finishes.
    assert!(check(&f, &wf_id, "all_done").is_err());
    f.wf.intake_tick().unwrap();
    assert_eq!(f.issues.issue("acme/app#41").unwrap().state, "open");
    set_run_status(&f, &wf_id, "completed");
    let checked = check(&f, &wf_id, "all_done").unwrap();
    assert_eq!(checked["closed"], true);
    // A replayed check cannot close it again (say after someone reopened it).
    assert!(check(&f, &wf_id, "all_done").is_err());
    assert_eq!(intake_state(&f, "#41"), "closed");

    // A run that stopped is never checked.
    f.issues.add(clear_issue("acme/app#42", &[]));
    let r = work(&f, &tamma(), "#42");
    let stopped = r["workflow_id"].as_str().unwrap().to_owned();
    set_run_status(&f, &stopped, "failed");
    f.wf.intake_tick().unwrap();
    assert!(check(&f, &stopped, "all_done").is_err());
    assert_eq!(f.issues.issue("acme/app#42").unwrap().state, "open");
}

#[test]
fn a_claimed_issue_starts_once_and_a_claim_cut_off_by_a_restart_expires() {
    let f = fx(100);
    f.issues.add(vague_issue("acme/app#43"));
    let r = work(&f, &tamma(), "#43");
    assert_eq!(r["state"], "needs_you");
    // Another request is starting work on it right now.
    sql(
        &f,
        "UPDATE intakes SET state = 'starting' WHERE issue = '#43'",
    );
    let fresh = RecordingIssues::new();
    fresh.add(clear_issue("acme/app#43", &[]));
    f.wf.set_issue_tracker(fresh);
    let r = work(&f, &tamma(), "acme/app#43");
    assert!(r["message"]
        .as_str()
        .unwrap()
        .contains("already working on #43"));
    assert_eq!(workflows(&f), 0);
    assert_eq!(f.h.events_of("ORC.INTAKE.VERDICT").len(), 1);
    // That start never finished (a restart cut it off): after a while it no longer blocks.
    f.h.clock.advance(11 * 60_000);
    let r = work(&f, &tamma(), "#43");
    assert_eq!(r["state"], "running", "{r}");
    assert_eq!(workflows(&f), 1);
}

/// Wraps a recording tracker; closing fails as told (refused, or with an unknown outcome).
#[derive(Debug)]
struct FlakyClose {
    inner: Arc<RecordingIssues>,
    fail: Mutex<Option<bool>>,
}

impl tamma_workflows::issues::IssueTracker for FlakyClose {
    fn serves(&self, ctx: &tamma_workflows::issues::IssueContext, tracker: Tracker) -> bool {
        self.inner.serves(ctx, tracker)
    }
    fn read(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        issue: &tamma_workflows::issues::IssueRef,
    ) -> Result<Issue, tamma_workflows::ports::PortError> {
        self.inner.read(ctx, issue)
    }
    fn update(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        issue: &tamma_workflows::issues::IssueRef,
        change: &tamma_workflows::issues::IssueChange,
        command_id: &str,
        confirmed: bool,
    ) -> Result<Value, tamma_workflows::ports::PortError> {
        let closing = change.state == Some(tamma_workflows::issues::IssueState::Closed);
        if let (true, Some(unknown)) = (closing, *self.fail.lock().unwrap()) {
            return Err(tamma_workflows::ports::PortError {
                reason: None,
                message: "the tracker did not answer".into(),
                retryable: false,
                outcome_unknown: unknown,
                data: None,
            });
        }
        self.inner.update(ctx, issue, change, command_id, confirmed)
    }
    fn search(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        query: &tamma_workflows::issues::AlertQuery,
    ) -> Result<Vec<AlertItem>, tamma_workflows::ports::PortError> {
        self.inner.search(ctx, query)
    }
}

#[test]
fn done_permits_one_close_even_when_a_close_fails_or_is_cut_off() {
    let f = fx(100);
    let flaky = Arc::new(FlakyClose {
        inner: f.issues.clone(),
        fail: Mutex::new(None),
    });
    f.wf.set_issue_tracker(flaky.clone());
    f.issues.add(clear_issue("acme/app#44", &[]));
    let r = work(&f, &tamma(), "#44");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    set_run_status(&f, &wf_id, "completed");
    f.wf.intake_tick().unwrap();

    // The tracker refuses the close: the permit comes back, the issue stays open.
    *flaky.fail.lock().unwrap() = Some(false);
    let checked = check(&f, &wf_id, "all_done").unwrap();
    assert_eq!(checked["closed"], false);
    assert!(chat(&f).iter().any(|t| t.contains("could not post")));
    assert_eq!(intake_state(&f, "#44"), "done");

    // The next close is cut off with an unknown outcome: its permit is held, so a second
    // close cannot use it meanwhile.
    *flaky.fail.lock().unwrap() = Some(true);
    assert!(close_by(&f, &agent(), "#44").is_err());
    assert_eq!(intake_state(&f, "#44"), "closing");
    *flaky.fail.lock().unwrap() = None;
    let e = close_by(&f, &tamma(), "#44").unwrap_err();
    assert!(e.message.contains("completion check"), "{}", e.message);
    // Later the tick looks: the issue is still open, so the permit ends and the person hears.
    f.wf.intake_tick().unwrap();
    assert_eq!(intake_state(&f, "#44"), "closing", "too early to tell");
    f.h.clock.advance(11 * 60_000);
    f.wf.intake_tick().unwrap();
    assert_eq!(intake_state(&f, "#44"), "close_unconfirmed");
    assert!(chat(&f)
        .iter()
        .any(|t| t.contains("could not confirm that #44 was closed")));
    assert!(close_by(&f, &tamma(), "#44").is_err());
    assert_eq!(f.issues.issue("acme/app#44").unwrap().state, "open");
}

#[test]
fn a_stored_github_issue_is_never_looked_up_in_another_tracker() {
    let f = fx(100);
    let flaky = Arc::new(FlakyClose {
        inner: f.issues.clone(),
        fail: Mutex::new(None),
    });
    // A local tracker that has its own, closed, issue 44.
    let local = RecordingIssues::new();
    local.add(Issue {
        tracker: Tracker::Local,
        state: "closed".into(),
        ..clear_issue("local#44", &[])
    });
    f.wf.set_issue_sources(
        tamma_workflows::issue_sources::IssueSources::single(flaky.clone())
            .with(Tracker::Local, local.clone()),
    );
    f.issues.add(clear_issue("acme/app#44", &[]));
    let r = work(&f, &tamma(), "#44");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    set_run_status(&f, &wf_id, "completed");
    f.wf.intake_tick().unwrap();
    // The close is cut off with an unknown outcome, so the tick checks on it later.
    *flaky.fail.lock().unwrap() = Some(true);
    check(&f, &wf_id, "all_done").unwrap();
    assert_eq!(intake_state(&f, "#44"), "closing");
    // Meanwhile the project loses its GitHub origin: a bare `#44` would now mean the local
    // tracker. The stored row still names GitHub, so the tick reads GitHub's issue 44.
    f.issues.set_serves(Tracker::Github, false);
    f.h.clock.advance(11 * 60_000);
    f.wf.intake_tick().unwrap();
    assert_eq!(intake_state(&f, "#44"), "close_unconfirmed");
    assert!(local.reads().is_empty(), "never read in the local tracker");
    assert!(
        f.issues.reads().iter().any(|(_, r)| r == "#44"),
        "{:?}",
        f.issues.reads()
    );
}

#[test]
fn the_verdict_reaches_the_chat_when_posting_on_the_issue_is_off() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#45", &[]));
    set_action(&f, "tool:issue.update", None, Some(false));
    let r = work(&f, &tamma(), "#45");
    assert_eq!(r["comment"], "denied");
    assert!(f.issues.updates().is_empty());
    let said = chat(&f);
    let verdict = said.iter().find(|t| t.starts_with("#45:")).unwrap();
    assert!(
        verdict.contains("updating issues is turned off"),
        "{verdict}"
    );
    assert!(!verdict.contains("needs your OK"));
}

#[test]
fn every_pause_is_posted_on_the_issue() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#46", &[]));
    let r = work(&f, &tamma(), "#46");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    for status in ["waiting", "running", "waiting"] {
        set_run_status(&f, &wf_id, status);
        f.wf.intake_tick().unwrap();
    }
    let pauses = comments(&f)
        .iter()
        .filter(|c| c.contains("waiting for your decision"))
        .count();
    assert_eq!(pauses, 2);
}

/// Merges the run's branch into the project's `main` (local only, no remote).
#[derive(Debug)]
struct LocalMerge;

impl tamma_workflows::ports::Forge for LocalMerge {
    fn skip(
        &self,
        req: &tamma_workflows::ports::EffectRequest,
    ) -> Result<Option<Value>, tamma_workflows::ports::PortError> {
        Ok(matches!(
            req.action_key.as_str(),
            "effect:git.push" | "effect:forge.pr.create"
        )
        .then(|| json!({"mode": "local", "skipped": req.action_key})))
    }

    fn reconcile(&self, _effect_key: &str) -> Option<Value> {
        None
    }

    fn perform(
        &self,
        req: &tamma_workflows::ports::EffectRequest,
    ) -> Result<Value, tamma_workflows::ports::PortError> {
        let repo = req.repo_path.as_deref().unwrap();
        let head = req.head.as_deref().unwrap();
        common::git(repo, &["merge", "--ff-only", head]);
        Ok(json!({"mode": "local", "merged": true, "base": "main", "head": head}))
    }
}

/// Tamma's completion check: every asked-for item is done, or one is still missing.
#[derive(Debug)]
struct CompletionReview {
    missing: Mutex<Option<&'static str>>,
}

impl tamma_workflows::ports::ChatModel for CompletionReview {
    fn reply(
        &self,
        req: &tamma_workflows::ports::ChatRequest,
    ) -> Result<tamma_workflows::ports::ChatReply, tamma_workflows::ports::PortError> {
        let (_, raw) = req
            .prompt
            .split_once("Evidence:\n")
            .ok_or_else(|| tamma_workflows::ports::PortError::fatal("not a completion check"))?;
        let ev: Value = serde_json::from_str(raw).unwrap();
        let mut groups: Vec<Vec<Value>> = ev["sources"]
            .as_array()
            .unwrap()
            .iter()
            .map(|_| vec![json!({"text": "Saving an empty file works", "done": true})])
            .collect();
        if groups.is_empty() {
            groups.push(vec![json!({"text": "Request", "done": true})]);
        }
        if let Some(missing) = *self.missing.lock().unwrap() {
            groups[0].push(json!({"text": missing, "done": false}));
        }
        let tasks = vec![true; ev["plan_tasks"].as_array().map_or(0, Vec::len)];
        Ok(tamma_workflows::ports::ChatReply {
            text: json!({"landing_goal": "local_merge", "sources": groups, "tasks": tasks})
                .to_string(),
            tool_calls: vec![],
            provider_instance_id: Some("tamma-chat".into()),
            output_tokens: 32,
        })
    }
}

/// A Tamma runtime over `h`'s state whose runs really implement, test and merge, then face
/// the completion check. Opening a second one over the same state is a restart.
fn open_real(
    h: &Harness,
    repo: &std::path::Path,
    review: &Arc<CompletionReview>,
    issues: Arc<dyn tamma_workflows::issues::IssueTracker>,
) -> Workflows {
    let mut cfg = h.config();
    cfg.ports.forge = Arc::new(LocalMerge);
    cfg.ports.chat = review.clone();
    let events = h.events.clone();
    let wf = common::open_after_tutorial(
        cfg,
        Arc::new(move |e: &tamma_workflows::WorkflowEvent| {
            events.lock().unwrap().push(e.clone());
            Ok(())
        }),
    )
    .unwrap();
    let folder = repo.to_path_buf();
    wf.set_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    wf.set_project_config(Arc::new(|_| {
        Ok(json!({
            "test_command": ["cargo", "test"],
            "confirmed_commands": [["cargo", "test"]],
        }))
    }));
    wf.set_issue_tracker(issues);
    wf
}

/// A project whose runs really implement, test and merge, then face the completion check.
fn real_run_fx(missing: Option<&'static str>) -> (Fx, Arc<CompletionReview>) {
    let (h, repo) = Harness::new().with_git();
    let review = Arc::new(CompletionReview {
        missing: Mutex::new(missing),
    });
    let issues = RecordingIssues::new();
    let wf = open_real(&h, &repo, &review, issues.clone());
    wf.governance_dial_set(json!({"value": 100}), "local:test")
        .unwrap();
    h.implementer.on(
        tamma_workflows::ports::ImplementPhase::Green,
        &[("src/lib.rs", "pub fn save() {}\n")],
    );
    // The new test fails first, then passes, then passes again after the merge.
    h.runner.outcomes(&[false, true, true]);
    (
        Fx {
            h,
            wf,
            issues,
            _repo: repo,
        },
        review,
    )
}

fn closes(f: &Fx) -> usize {
    f.issues
        .updates()
        .iter()
        .filter(|u| u.change.state == Some(tamma_workflows::issues::IssueState::Closed))
        .count()
}

#[test]
fn an_issue_closes_when_its_finished_run_passes_the_completion_check() {
    let (f, _) = real_run_fx(None);
    f.issues.add(clear_issue("acme/app#60", &[]));
    let r = work(&f, &tamma(), "#60");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(f.wf.drive(&wf_id).unwrap(), "completed");

    // The run's own completion check decided "all done", and the issue closed with it.
    let checked = f.h.events_of(tamma_workflows::completion::EVENT);
    assert_eq!(checked.len(), 1);
    assert_eq!(checked[0]["verdict"], "all_done");
    assert_eq!(f.issues.issue("acme/app#60").unwrap().state, "closed");
    assert_eq!(intake_state(&f, "#60"), "closed");
    assert!(comments(&f)
        .iter()
        .any(|c| c.contains("confirmed the work on #60 is done")));
    // A later tick finds nothing left to apply, so the issue is closed once.
    let tick = f.wf.intake_tick().unwrap();
    assert_eq!(tick["checked"], json!([]));
    let closes = f
        .issues
        .updates()
        .iter()
        .filter(|u| u.change.state == Some(tamma_workflows::issues::IssueState::Closed))
        .count();
    assert_eq!(closes, 1);
}

#[test]
fn an_issue_stays_open_when_the_completion_check_finds_work_left() {
    let (f, _) = real_run_fx(Some("Show a message when saving fails"));
    f.issues.add(clear_issue("acme/app#61", &[]));
    let r = work(&f, &tamma(), "#61");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(f.wf.drive(&wf_id).unwrap(), "completed");

    let checked = f.h.events_of(tamma_workflows::completion::EVENT);
    assert_eq!(checked.len(), 1);
    assert_eq!(checked[0]["verdict"], "not_finished");
    assert_eq!(f.issues.issue("acme/app#61").unwrap().state, "open");
    assert_eq!(intake_state(&f, "#61"), "not_done");
    assert!(comments(&f)
        .iter()
        .any(|c| c.contains("found work still to do on #61")));
    // No later tick or replay can close it on that verdict.
    f.wf.intake_tick().unwrap();
    assert!(f.wf.intake_completion_checked(&wf_id).is_err());
    assert_eq!(f.issues.issue("acme/app#61").unwrap().state, "open");
}

#[test]
fn a_resumed_run_that_was_not_finished_closes_the_issue_exactly_once() {
    let (f, review) = real_run_fx(Some("Show a message when saving fails"));
    f.issues.add(clear_issue("acme/app#62", &[]));
    let r = work(&f, &tamma(), "#62");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(f.wf.drive(&wf_id).unwrap(), "completed");
    assert_eq!(intake_state(&f, "#62"), "not_done");

    // The person continues the run; this time everything asked for is done.
    *review.missing.lock().unwrap() = None;
    let status =
        f.wf.workflow_resume(json!({"workflow_id": wf_id}), "local:test")
            .unwrap();
    assert_eq!(
        status["completion_check"]["verdict"], "all_done",
        "{status}"
    );
    assert_eq!(f.issues.issue("acme/app#62").unwrap().state, "closed");
    assert_eq!(intake_state(&f, "#62"), "closed");
    assert_eq!(closes(&f), 1);
    // Each completion check posted under its own command id: the second is not a replay.
    let checks: Vec<String> = f
        .issues
        .updates()
        .iter()
        .filter(|u| {
            u.change
                .comment
                .as_deref()
                .is_some_and(|c| c.contains("completion check"))
        })
        .map(|u| u.command_id.clone())
        .collect();
    assert_eq!(checks.len(), 2, "{checks:?}");
    assert_ne!(checks[0], checks[1]);
    // Nothing is left for the tick, and nothing closes twice.
    assert_eq!(f.wf.intake_tick().unwrap()["checked"], json!([]));
    assert_eq!(closes(&f), 1);
}

#[test]
fn a_resumed_failed_run_is_followed_again_and_closes_the_issue_once() {
    let (f, _) = real_run_fx(None);
    f.issues.add(clear_issue("acme/app#63", &[]));
    let r = work(&f, &tamma(), "#63");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    // The run fails before doing anything; the tick reports it stopped.
    set_run_status(&f, &wf_id, "failed");
    f.wf.intake_tick().unwrap();
    assert_eq!(intake_state(&f, "#63"), "stopped");
    assert!(comments(&f)
        .iter()
        .any(|c| c.contains("stopped before it finished")));

    let status =
        f.wf.workflow_resume(json!({"workflow_id": wf_id}), "local:test")
            .unwrap();
    assert_eq!(status["status"], "completed", "{status}");
    assert_eq!(status["completion_check"]["verdict"], "all_done");
    assert_eq!(f.issues.issue("acme/app#63").unwrap().state, "closed");
    assert_eq!(intake_state(&f, "#63"), "closed");
    assert_eq!(closes(&f), 1);
}

#[test]
fn a_restart_during_a_resumed_run_still_closes_the_issue_once() {
    let (f, review) = real_run_fx(Some("Show a message when saving fails"));
    f.issues.add(clear_issue("acme/app#64", &[]));
    let r = work(&f, &tamma(), "#64");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    assert_eq!(f.wf.drive(&wf_id).unwrap(), "completed");
    *review.missing.lock().unwrap() = None;
    // Resumed, then Tamma restarts before the run is driven again.
    f.wf.workflow_resume(json!({"workflow_id": wf_id, "wait": false}), "local:test")
        .unwrap();
    assert_eq!(intake_state(&f, "#64"), "running");
    let restarted = open_real(&f.h, &f._repo, &review, f.issues.clone());
    restarted.intake_tick().unwrap();
    assert_eq!(restarted.drive(&wf_id).unwrap(), "completed");
    assert_eq!(f.issues.issue("acme/app#64").unwrap().state, "closed");
    assert_eq!(intake_state(&f, "#64"), "closed");
    restarted.intake_tick().unwrap();
    assert_eq!(closes(&f), 1);
}

#[test]
fn a_restart_right_after_the_verdict_catches_up_without_a_finished_note() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#65", &[]));
    let r = work(&f, &tamma(), "#65");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    // The run completed and its verdict was committed, then Tamma stopped before acting on it.
    set_run_status(&f, &wf_id, "completed");
    record_check(&f, &wf_id, "all_done");
    let restarted = f.h.open();
    restarted.set_issue_tracker(f.issues.clone());
    let tick = restarted.intake_tick().unwrap();
    assert_eq!(tick["checked"][0]["closed"], true, "{tick}");
    assert_eq!(tick["updated"], json!([]), "no separate finished note");
    assert_eq!(f.issues.issue("acme/app#65").unwrap().state, "closed");
    assert!(!comments(&f).iter().any(|c| c.contains("is finished")));
    restarted.intake_tick().unwrap();
    assert_eq!(closes(&f), 1);
}

/// The daemon's Linear tracker: reads work (from the offline cache), updates do not yet.
#[derive(Debug)]
struct LinearReadOnly(Arc<RecordingIssues>);

impl tamma_workflows::issues::IssueTracker for LinearReadOnly {
    fn read(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        issue: &tamma_workflows::issues::IssueRef,
    ) -> Result<Issue, tamma_workflows::ports::PortError> {
        self.0.read(ctx, issue)
    }
    fn update(
        &self,
        _: &tamma_workflows::issues::IssueContext,
        _: &tamma_workflows::issues::IssueRef,
        _: &tamma_workflows::issues::IssueChange,
        _: &str,
        _: bool,
    ) -> Result<Value, tamma_workflows::ports::PortError> {
        Err(tamma_workflows::ports::PortError::fatal(
            "Updating Linear issues from Tamma is not available yet.",
        ))
    }
    fn search(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        query: &tamma_workflows::issues::AlertQuery,
    ) -> Result<Vec<AlertItem>, tamma_workflows::ports::PortError> {
        self.0.search(ctx, query)
    }
}

#[test]
fn a_linear_issue_is_worked_on_end_to_end_and_left_for_you_to_close() {
    let (f, review) = real_run_fx(None);
    let issues = RecordingIssues::new();
    issues.add(Issue {
        tracker: Tracker::Linear,
        ..clear_issue("ENG-12", &[])
    });
    let linear = Arc::new(LinearReadOnly(issues.clone()));
    f.wf.set_issue_tracker(linear.clone());
    let out =
        f.wf.orc_project_chat_from(
            json!({"text": "work on eng-12", "project_id": P, "command_id": "cmd-linear-12"}),
            "local-uid:1",
            None,
            true,
        )
        .unwrap();
    let wf_id = out["intake"]["result"]["workflow_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{out}"))
        .to_owned();
    // The verdict reached the chat; posting it on the Linear issue is not available yet.
    assert!(chat(&f)
        .iter()
        .any(|m| m.starts_with("ENG-12:") && m.contains("could not post")));
    assert_eq!(f.wf.drive(&wf_id).unwrap(), "completed");
    let checked = f.h.events_of(tamma_workflows::completion::EVENT);
    assert_eq!(checked.last().unwrap()["verdict"], "all_done");
    // Done, but the issue could not be closed from Tamma: the close is left for you.
    assert_eq!(issues.issue("ENG-12").unwrap().state, "open");
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let state: String = conn
        .query_row(
            "SELECT state FROM intakes WHERE project_id = ?1 AND issue = 'ENG-12'",
            [P],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "done");
    assert!(chat(&f).iter().any(
        |m| m.contains("confirmed the work on ENG-12 is done") && m.contains("could not post")
    ));
    drop(review);
}

#[test]
fn start_work_triggers_start_a_few_runs_at_a_time_and_queue_the_rest() {
    let f = fx(100);
    let woken = waker(&f);
    for n in 71..76 {
        f.issues
            .add(clear_issue(&format!("acme/app#{n}"), &["tamma"]));
    }
    let w = f
        .wf
        .builtin_tool_call(
            &person(),
            "watch.alert",
            json!({"labels": "tamma", "repo": "acme/app", "start_work": true, "interval_minutes": 5}),
        )
        .unwrap();
    assert_eq!(w["status"], "completed");
    f.issues.push_search(vec![]);
    f.wf.watch_tick().unwrap();
    f.issues.push_search(
        (71..76)
            .map(|n| AlertItem {
                key: format!("#{n}"),
                updated_at: "t1".into(),
                labels: vec!["tamma".into()],
            })
            .collect(),
    );
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    run_wakes(&f, &woken);
    // Two run at once in a project; the other three wait their turn.
    assert_eq!(workflows(&f), 2);
    let queued = || {
        (71..76)
            .filter(|n| intake_state(&f, &format!("#{n}")) == "queued")
            .count()
    };
    assert_eq!(queued(), 3);
    assert_eq!(
        chat(&f)
            .iter()
            .filter(|m| m.contains("will start on it when earlier work finishes"))
            .count(),
        3
    );
    // Nothing more starts while both are still running.
    f.wf.intake_tick().unwrap();
    assert_eq!(workflows(&f), 2);

    // One finishes: the oldest queued issue starts.
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let first: String = conn
        .query_row(
            "SELECT workflow_id FROM workflows ORDER BY created_at, workflow_id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    set_run_status(&f, &first, "waiting");
    let tick = f.wf.intake_tick().unwrap();
    assert_eq!(tick["started"].as_array().unwrap().len(), 1, "{tick}");
    assert_eq!(workflows(&f), 3);
    assert_eq!(queued(), 2);

    // Tamma also runs at most four at once across all projects.
    conn.execute(
        "UPDATE workflows SET status = 'running', project_id = 'proj-other'",
        [],
    )
    .unwrap();
    let running: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM workflows WHERE status = 'running'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(running, 3);
    let tick = f.wf.intake_tick().unwrap();
    assert_eq!(tick["started"].as_array().unwrap().len(), 1, "{tick}");
    assert_eq!(queued(), 1);
    // Four are running now, none in this project: the last one still waits.
    let tick = f.wf.intake_tick().unwrap();
    assert_eq!(tick["started"], json!([]), "{tick}");
    assert_eq!(queued(), 1);
}

/// Each project's watcher sees its own search results; reads can be slowed down so that
/// concurrent starts overlap.
#[derive(Debug)]
struct ProjectSearches {
    inner: Arc<RecordingIssues>,
    results: Mutex<std::collections::HashMap<String, Vec<Vec<AlertItem>>>>,
    read_delay: std::time::Duration,
}

impl ProjectSearches {
    fn new(inner: Arc<RecordingIssues>, read_delay_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            inner,
            results: Mutex::new(std::collections::HashMap::new()),
            read_delay: std::time::Duration::from_millis(read_delay_ms),
        })
    }
    fn push(&self, project: &str, keys: &[u32]) {
        let items = keys
            .iter()
            .map(|n| AlertItem {
                key: format!("#{n}"),
                updated_at: "t1".into(),
                labels: vec!["tamma".into()],
            })
            .collect();
        self.results
            .lock()
            .unwrap()
            .entry(project.to_owned())
            .or_default()
            .push(items);
    }
}

impl tamma_workflows::issues::IssueTracker for ProjectSearches {
    fn read(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        issue: &tamma_workflows::issues::IssueRef,
    ) -> Result<Issue, tamma_workflows::ports::PortError> {
        std::thread::sleep(self.read_delay);
        self.inner.read(ctx, issue)
    }
    fn update(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        issue: &tamma_workflows::issues::IssueRef,
        change: &tamma_workflows::issues::IssueChange,
        command_id: &str,
        confirmed: bool,
    ) -> Result<Value, tamma_workflows::ports::PortError> {
        self.inner.update(ctx, issue, change, command_id, confirmed)
    }
    fn search(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        _: &tamma_workflows::issues::AlertQuery,
    ) -> Result<Vec<AlertItem>, tamma_workflows::ports::PortError> {
        let mut results = self.results.lock().unwrap();
        let queue = results.entry(ctx.project_id.clone()).or_default();
        Ok(if queue.is_empty() {
            vec![]
        } else {
            queue.remove(0)
        })
    }
}

#[test]
fn a_github_event_makes_the_projects_issue_watchers_look_now() {
    let f = fx(100);
    let woken = waker(&f);
    f.issues.add(clear_issue("acme/app#21", &["tamma"]));
    start_work_watcher(&f, P);
    // The issue appears, but the watcher is not due for another five minutes.
    let found = vec![AlertItem {
        key: "#21".into(),
        updated_at: "t1".into(),
        labels: vec!["tamma".into()],
    }];
    f.issues.push_search(found.clone());
    f.wf.watch_tick().unwrap();
    run_wakes(&f, &woken);
    assert_eq!(workflows(&f), 0);
    // Another project's event moves nothing here.
    assert_eq!(f.wf.github_nudge("proj-other").unwrap(), 0);
    // GitHub says the repository changed: the watcher looks now and its own rules apply.
    assert_eq!(f.wf.github_nudge(P).unwrap(), 1);
    f.issues.push_search(found);
    f.wf.watch_tick().unwrap();
    run_wakes(&f, &woken);
    assert_eq!(workflows(&f), 1);
    assert_eq!(f.h.events_of("ORC.INTAKE.VERDICT").len(), 1);
}

/// A person's start-work watcher in `project`, past its quiet first look.
fn start_work_watcher(f: &Fx, project: &str) {
    let w = f
        .wf
        .builtin_tool_call(
            &ToolCaller::Person {
                project_id: project.into(),
                principal: "local-uid:1".into(),
                confirmed: true,
            },
            "watch.alert",
            json!({"labels": "tamma", "repo": "acme/app", "start_work": true, "interval_minutes": 5}),
        )
        .unwrap();
    assert_eq!(w["status"], "completed", "{w}");
    f.wf.watch_tick().unwrap();
}

fn sql_rows(f: &Fx, query: &str) -> Vec<(String, String)> {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    let mut stmt = conn.prepare(query).unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<(String, String)>>>()
        .unwrap();
    rows
}

/// `issue -> state` for one project's intakes.
fn states(f: &Fx, project: &str) -> std::collections::BTreeMap<String, String> {
    sql_rows(
        f,
        &format!("SELECT issue, state FROM intakes WHERE project_id = '{project}'"),
    )
    .into_iter()
    .collect()
}

fn running_per_project(f: &Fx) -> std::collections::BTreeMap<String, usize> {
    let mut out = std::collections::BTreeMap::new();
    for (project, _) in sql_rows(
        f,
        "SELECT project_id, workflow_id FROM workflows WHERE status = 'running'",
    ) {
        *out.entry(project).or_insert(0) += 1;
    }
    out
}

#[test]
fn concurrent_start_work_triggers_never_start_more_than_the_limits() {
    let f = fx(100);
    let woken = waker(&f);
    for n in 81..90 {
        f.issues
            .add(clear_issue(&format!("acme/app#{n}"), &["tamma"]));
    }
    let searches = ProjectSearches::new(f.issues.clone(), 30);
    f.wf.set_issue_tracker(searches.clone());
    let projects = ["proj-a", "proj-b", "proj-c"];
    for p in projects {
        start_work_watcher(&f, p);
    }
    for (i, p) in projects.iter().enumerate() {
        let base = 81 + 3 * i as u32;
        searches.push(p, &[base, base + 1, base + 2]);
    }
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    let pending: Vec<String> = woken.lock().unwrap().drain(..).collect();
    assert_eq!(pending.len(), 3);
    // Every trigger and a few ticks race each other; tracker reads are slow.
    std::thread::scope(|scope| {
        for (m, p) in pending.iter().zip(projects) {
            let wf = &f.wf;
            scope.spawn(move || wf.orc_wake(p, m).unwrap());
        }
        for _ in 0..3 {
            let wf = &f.wf;
            scope.spawn(move || wf.intake_tick().unwrap());
        }
    });
    let running = running_per_project(&f);
    assert_eq!(running.values().sum::<usize>(), 4, "{running:?}");
    assert!(running.values().all(|n| *n <= 2), "{running:?}");
    // Fair: every project got a start before any got its second.
    assert_eq!(running.len(), 3, "{running:?}");
    let queued: usize = projects
        .iter()
        .map(|p| states(&f, p).values().filter(|s| *s == "queued").count())
        .sum();
    assert_eq!(queued, 5);
}

#[test]
fn the_queue_is_first_in_first_out_and_fair_between_projects() {
    let f = fx(100);
    for n in 91..97 {
        f.issues
            .add(clear_issue(&format!("acme/app#{n}"), &["tamma"]));
    }
    let searches = ProjectSearches::new(f.issues.clone(), 0);
    f.wf.set_issue_tracker(searches.clone());
    start_work_watcher(&f, "proj-a");
    start_work_watcher(&f, "proj-b");
    // proj-a's backlog is queued first; proj-b's arrives later.
    searches.push("proj-a", &[91, 92, 93, 94]);
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    searches.push("proj-b", &[95, 96]);
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    f.wf.intake_tick().unwrap();
    let a = states(&f, "proj-a");
    let b = states(&f, "proj-b");
    // Oldest first within proj-a, and proj-b is not starved by proj-a's older backlog.
    assert_eq!(
        [&a["#91"], &a["#92"], &a["#93"], &a["#94"]],
        ["running", "running", "queued", "queued"]
    );
    assert_eq!([&b["#95"], &b["#96"]], ["running", "running"]);
    // proj-a's first run finishes: its next oldest issue starts.
    let first = sql_rows(
        &f,
        "SELECT workflow_id, issue FROM intakes WHERE project_id = 'proj-a' AND issue = '#91'",
    );
    set_run_status(&f, &first[0].0, "waiting");
    f.wf.intake_tick().unwrap();
    let a = states(&f, "proj-a");
    assert_eq!([&a["#93"], &a["#94"]], ["running", "queued"]);
}

#[test]
fn a_restart_in_the_middle_of_a_batch_loses_none_of_it() {
    let f = fx(100);
    let woken = waker(&f);
    for n in 101..106 {
        f.issues
            .add(clear_issue(&format!("acme/app#{n}"), &["tamma"]));
    }
    let searches = ProjectSearches::new(f.issues.clone(), 0);
    f.wf.set_issue_tracker(searches.clone());
    start_work_watcher(&f, P);
    searches.push(P, &[101, 102, 103, 104, 105]);
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    // The whole batch was queued with the trigger, before any of it was worked on.
    assert_eq!(states(&f, P).values().filter(|s| *s == "queued").count(), 5);
    // Tamma stops while the trigger is being handled.
    let message = woken.lock().unwrap().drain(..).next().unwrap();
    sql(
        &f,
        &format!("UPDATE orc_messages SET state = 'waking' WHERE message_id = '{message}'"),
    );
    let restarted = f.h.open();
    restarted.set_issue_tracker(searches.clone());
    restarted.recover().unwrap();
    restarted.intake_tick().unwrap();
    let after = states(&f, P);
    assert_eq!(after.len(), 5, "{after:?}");
    assert_eq!(after.values().filter(|s| *s == "running").count(), 2);
    assert_eq!(after.values().filter(|s| *s == "queued").count(), 3);
    // Later polls do not drop the rest either: they start as earlier work finishes.
    for (workflow_id, _) in sql_rows(
        &f,
        "SELECT workflow_id, issue FROM intakes WHERE state = 'running'",
    ) {
        set_run_status(&f, &workflow_id, "waiting");
    }
    restarted.intake_tick().unwrap();
    assert_eq!(states(&f, P).values().filter(|s| *s == "queued").count(), 1);
}

#[test]
fn a_start_cut_off_by_a_restart_is_recovered() {
    let f = fx(100);
    // A start that never reached the run: back to the queue, then started.
    f.issues.add(clear_issue("acme/app#111", &["tamma"]));
    let searches = ProjectSearches::new(f.issues.clone(), 0);
    f.wf.set_issue_tracker(searches.clone());
    start_work_watcher(&f, P);
    searches.push(P, &[111]);
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    sql(
        &f,
        "UPDATE intakes SET state = 'starting', claimed_at_ms = 0 WHERE issue = '#111'",
    );
    assert_eq!(workflows(&f), 0);
    let tick = f.wf.intake_tick().unwrap();
    assert_eq!(tick["recovered"], 1, "{tick}");
    assert_eq!(intake_state(&f, "#111"), "running");
    assert_eq!(workflows(&f), 1);

    // A start whose run was already created: the intake follows that run, no second one.
    f.issues.add(clear_issue("acme/app#112", &[]));
    let r = work(&f, &tamma(), "#112");
    let wf_id = r["workflow_id"].as_str().unwrap().to_owned();
    sql(
        &f,
        "UPDATE intakes SET state = 'starting', workflow_id = NULL, claimed_at_ms = 0
         WHERE issue = '#112'",
    );
    let tick = f.wf.intake_tick().unwrap();
    assert_eq!(tick["recovered"], 1, "{tick}");
    assert_eq!(intake_state(&f, "#112"), "running");
    let followed = sql_rows(
        &f,
        "SELECT workflow_id, state FROM intakes WHERE issue = '#112'",
    );
    assert_eq!(followed[0].0, wf_id);
    assert_eq!(workflows(&f), 2);
}

#[test]
fn a_stuck_run_does_not_hold_the_queue_forever() {
    let f = fx(100);
    for n in 121..125 {
        f.issues
            .add(clear_issue(&format!("acme/app#{n}"), &["tamma"]));
    }
    let searches = ProjectSearches::new(f.issues.clone(), 0);
    f.wf.set_issue_tracker(searches.clone());
    start_work_watcher(&f, P);
    searches.push(P, &[121, 122, 123, 124]);
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    f.wf.intake_tick().unwrap();
    assert_eq!(workflows(&f), 2);
    // Nothing drives the two runs and nothing changes for a while: they stop counting.
    f.h.clock.advance(11 * 60_000);
    f.wf.intake_tick().unwrap();
    assert_eq!(workflows(&f), 4);
    assert_eq!(states(&f, P).values().filter(|s| *s == "queued").count(), 0);
}

/// Holds the first issue update (a start's verdict comment) until the test releases it, so the
/// test can act while that start is part way through.
#[derive(Debug)]
struct HoldFirstUpdate {
    inner: Arc<RecordingIssues>,
    first: std::sync::atomic::AtomicBool,
    reached: std::sync::Barrier,
    release: std::sync::Barrier,
}

impl HoldFirstUpdate {
    fn new(inner: Arc<RecordingIssues>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            first: std::sync::atomic::AtomicBool::new(true),
            reached: std::sync::Barrier::new(2),
            release: std::sync::Barrier::new(2),
        })
    }
}

impl tamma_workflows::issues::IssueTracker for HoldFirstUpdate {
    fn read(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        issue: &tamma_workflows::issues::IssueRef,
    ) -> Result<Issue, tamma_workflows::ports::PortError> {
        self.inner.read(ctx, issue)
    }
    fn update(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        issue: &tamma_workflows::issues::IssueRef,
        change: &tamma_workflows::issues::IssueChange,
        command_id: &str,
        confirmed: bool,
    ) -> Result<Value, tamma_workflows::ports::PortError> {
        if self.first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.reached.wait();
            self.release.wait();
        }
        self.inner.update(ctx, issue, change, command_id, confirmed)
    }
    fn search(
        &self,
        ctx: &tamma_workflows::issues::IssueContext,
        query: &tamma_workflows::issues::AlertQuery,
    ) -> Result<Vec<AlertItem>, tamma_workflows::ports::PortError> {
        self.inner.search(ctx, query)
    }
}

fn intake_workflow(f: &Fx, issue: &str) -> Option<String> {
    let conn =
        rusqlite::Connection::open(f.h.base.join("state/workflows/workflows.sqlite")).unwrap();
    conn.query_row(
        "SELECT workflow_id FROM intakes WHERE issue = ?1",
        [issue],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn asking_again_after_a_cut_off_start_follows_the_run_it_created() {
    let f = fx(75);
    f.issues.add(clear_issue("acme/app#131", &[]));
    let first = work(&f, &person(), "#131");
    let wf_id = first["workflow_id"].as_str().unwrap().to_owned();
    // Cut off after the run was created, before the intake recorded it; long enough ago
    // that the claim is stale, and no tick has run since.
    sql(
        &f,
        "UPDATE intakes SET state = 'starting', workflow_id = NULL, claimed_at_ms = 0
         WHERE issue = '#131'",
    );
    let again = work(&f, &person(), "#131");
    assert!(
        again["message"]
            .as_str()
            .unwrap_or_default()
            .contains("already working"),
        "{again}"
    );
    assert_eq!(again["workflow_id"], wf_id.as_str());
    assert_eq!(intake_state(&f, "#131"), "running");
    assert_eq!(intake_workflow(&f, "#131").as_deref(), Some(wf_id.as_str()));
    assert_eq!(workflows(&f), 1);
}

#[test]
fn a_start_that_lost_its_claim_creates_no_run() {
    // Fully automatic, so the start's verdict comment reaches the tracker (and is held there).
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#132", &[]));
    let hold = HoldFirstUpdate::new(f.issues.clone());
    f.wf.set_issue_tracker(hold.clone());
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| work(&f, &person(), "#132"));
        hold.reached.wait();
        // The first start stalls past the stale limit: recovery settles it and the person
        // asks again, which starts the run.
        f.h.clock.advance(11 * 60_000);
        f.wf.intake_tick().unwrap();
        assert_eq!(intake_state(&f, "#132"), "failed");
        let again = work(&f, &person(), "#132");
        assert_eq!(again["state"], "running", "{again}");
        // The stalled start resumes: it no longer owns the issue, so it starts nothing.
        hold.release.wait();
        let late = slow.join().unwrap();
        assert!(
            late["message"]
                .as_str()
                .unwrap_or_default()
                .contains("already working"),
            "{late}"
        );
        assert_eq!(late["workflow_id"], again["workflow_id"]);
    });
    assert_eq!(workflows(&f), 1);
    assert_eq!(intake_state(&f, "#132"), "running");
}

#[test]
fn a_persons_cut_off_start_is_not_rerun_as_a_watcher_start() {
    let f = fx(75);
    f.issues.add(clear_issue("acme/app#133", &[]));
    work(&f, &person(), "#133");
    // A later attempt cut off before it created its run.
    sql(
        &f,
        "UPDATE intakes SET state = 'starting', workflow_id = NULL, claimed_at_ms = 0,
            attempt = attempt + 1
         WHERE issue = '#133'",
    );
    let tick = f.wf.intake_tick().unwrap();
    assert_eq!(tick["recovered"], 1, "{tick}");
    assert_eq!(intake_state(&f, "#133"), "failed");
    assert_eq!(workflows(&f), 1);
    let said = chat(&f);
    assert!(
        said.iter()
            .any(|m| m.contains("#133 was cut off") && m.contains("work on issue #133")),
        "{said:?}"
    );
    assert!(
        !said.iter().any(|m| m.contains("A watcher found #133")),
        "{said:?}"
    );
}

#[test]
fn recovery_and_a_new_request_together_start_one_run() {
    let f = fx(100);
    for n in 141..149 {
        f.issues
            .add(clear_issue(&format!("acme/app#{n}"), &["tamma"]));
    }
    let searches = ProjectSearches::new(f.issues.clone(), 0);
    f.wf.set_issue_tracker(searches.clone());
    start_work_watcher(&f, P);
    searches.push(P, &(141..149).collect::<Vec<_>>());
    f.h.clock.advance(6 * 60_000);
    f.wf.watch_tick().unwrap();
    // Park the batch; each round below races one issue on its own.
    sql(
        &f,
        "UPDATE intakes SET state = 'stopped' WHERE state = 'queued'",
    );
    for n in 141..149 {
        let issue = format!("#{n}");
        // A watcher's start cut off by a restart, recovered while a person asks for it.
        sql(
            &f,
            &format!(
                "UPDATE intakes SET state = 'starting', claimed_at_ms = 0 WHERE issue = '{issue}'"
            ),
        );
        let before = workflows(&f);
        std::thread::scope(|scope| {
            scope.spawn(|| f.wf.intake_tick().unwrap());
            scope.spawn(|| work(&f, &person(), &issue));
        });
        f.wf.intake_tick().unwrap();
        assert_eq!(workflows(&f), before + 1, "{issue}");
        assert_eq!(intake_state(&f, &issue), "running", "{issue}");
        // Make room for the next one.
        let wf = intake_workflow(&f, &issue).unwrap();
        sql(
            &f,
            &format!("UPDATE workflows SET status = 'completed' WHERE workflow_id = '{wf}'"),
        );
        sql(
            &f,
            &format!("UPDATE intakes SET state = 'stopped' WHERE issue = '{issue}'"),
        );
    }
}

/// Working on an issue starts its run like any other start, so it needs the work ranked: until
/// then the intake fails with the reason in chat and starts nothing, and asking again once the
/// work is ranked starts the run.
#[test]
fn an_intake_waits_for_the_work_to_be_ranked() {
    let f = fx(100);
    f.issues.add(clear_issue("acme/app#140", &[]));
    f.h.agent
        .set_not_ready(Some(tamma_workflows::WorkflowError::coded(
            tamma_core::ErrorCode::Conflict,
            "ROLES.NEEDS_RANKING",
            "Choose which accounts do each kind of work first.",
        )));
    let refused = work(&f, &person(), "#140");
    assert_eq!(refused["state"], "failed", "{refused}");
    assert_eq!(intake_state(&f, "#140"), "failed");
    assert_eq!(workflows(&f), 0);
    assert!(
        chat(&f).iter().any(|m| m
            == "Tamma could not start work on #140: Choose which accounts do each kind of work first."),
        "{:?}",
        chat(&f)
    );

    f.h.agent.set_not_ready(None);
    let started = work(&f, &person(), "#140");
    assert_eq!(started["state"], "running", "{started}");
    assert_eq!(workflows(&f), 1);
}
