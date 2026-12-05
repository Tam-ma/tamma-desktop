//! Reopen persisted waits through the commands used at daemon startup.
#![allow(clippy::unwrap_used)]
mod common;
use common::Harness;
use serde_json::json;
use std::sync::{Arc, Mutex};
use tamma_workflows::requirements::{
    ActiveRun, Advance, LocalBackend, ReqReceipt, RequirementsBackend, RunContext,
};
use tamma_workflows::Result;

fn seed_wait(h: &Harness, id: &str, thread: &str) {
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let wait = json!({"wait_id":"wait-1","stage_id":"ask","kind":"question","question":"Who uses this?",
        "questions":[{"id":"q1","text":"Who uses this?"}],
        "options":[{"id":"answer","label":"Answer"},{"id":"proceed","label":"Proceed"}]});
    db.execute("INSERT INTO requirements_runs
        (run_id, workflow_id, engine, remote_run_id, project_id, thread_id, wire_thread_id, origin,
         status, phase, stage, waiting_for, wait, bookmark_token, max_rounds, started_at_ms, updated_at_ms)
        VALUES (?1,'desktop-requirements','brain',?1,'shop',?2,?2,'chat',
         'active','human','ask','human',?3,'saved-token',2,0,0)",
        rusqlite::params![id,thread,wait.to_string()]).unwrap();
    db.execute(
        "INSERT INTO requirements_data(run_id,request) VALUES (?1,'Export invoices')",
        [id],
    )
    .unwrap();
}

#[test]
fn retries_of_an_answer_survive_reopening_without_a_second_answer_round() {
    let h = Harness::new();
    let wf = h.open();
    seed_wait(&h, "req-one", "invoices");
    wf.set_kicker(Arc::new(|_| {}));
    let base =
        json!({"run_id":"req-one","wait_id":"wait-1","choice":"answer","command_id":"answer-1"});
    for (field, value) in [
        ("note", json!("  ")),
        (
            "answers",
            json!([{"question_id":"other","answer":"Admins"}]),
        ),
        ("choice", json!("approve")),
        ("wait_id", json!("old")),
    ] {
        let mut invalid = base.clone();
        invalid[field] = value;
        assert!(wf.requirements_respond(invalid, "local:test").is_err());
        let saved = wf.requirements_get(json!({"run_id":"req-one"})).unwrap();
        assert_eq!(saved["answers"], json!([]));
        assert_eq!(saved["wait"]["wait_id"], "wait-1");
    }
    let mut answer = base;
    answer["note"] = json!("Admins only");
    wf.requirements_respond(answer.clone(), "local:test")
        .unwrap();
    drop(wf);
    let reopened = h.open();
    reopened
        .requirements_respond(answer.clone(), "local:test")
        .unwrap();
    answer["note"] = json!("Different instruction");
    assert!(reopened.requirements_respond(answer, "local:test").is_err());
    let saved = reopened
        .requirements_get(json!({"run_id":"req-one"}))
        .unwrap();
    let rounds = saved["answers"].as_array().unwrap();
    assert_eq!(rounds.len(), 1);
    assert_eq!(rounds[0]["note"], "Admins only");
}

#[derive(Debug)]
struct Directory(LocalBackend);
impl RequirementsBackend for Directory {
    fn workflow_id(&self) -> &'static str {
        "desktop-requirements"
    }
    fn engine(&self) -> &'static str {
        "brain"
    }
    fn start(&self, id: &str, ctx: &RunContext, max: u32, now: i64) -> Result<Advance> {
        self.0.start(id, ctx, max, now)
    }
    fn next_step(&self, t: &str, seq: u32, s: &str, r: &ReqReceipt, n: i64) -> Result<Advance> {
        self.0.next_step(t, seq, s, r, n)
    }
    fn cancel(&self, t: &str) -> Result<Advance> {
        self.0.cancel(t)
    }
    fn respond(&self, t: &str, w: &str, c: &str, n: i64) -> Result<Advance> {
        self.0.respond(t, w, c, n)
    }
    fn active(&self, thread: Option<&str>) -> Result<Option<Vec<ActiveRun>>> {
        Ok(Some(if thread == Some("present") {
            vec![ActiveRun {
                remote_run_id: "req-present".into(),
                workflow_id: self.workflow_id().into(),
                stage_id: "ask".into(),
                stage_label: "Awaiting answers".into(),
                waiting_for: "human".into(),
                wait: None,
                round: 1,
                thread_id: Some("present".into()),
                updated_at_ms: 1,
            }]
        } else {
            vec![]
        }))
    }
}

fn resumed_directory() -> Harness {
    let h = Harness::new();
    let wf = h.open();
    for thread in ["present", "expired"] {
        seed_wait(&h, &format!("req-{thread}"), thread);
    }
    wf.set_requirements_brain(Arc::new(Directory(LocalBackend::default())));
    let queued = Arc::new(Mutex::new(Vec::new()));
    let sink = queued.clone();
    wf.set_kicker(Arc::new(move |id| sink.lock().unwrap().push(id)));
    wf.requirements_resume(json!({"project_id":"shop"}))
        .unwrap();
    assert_eq!(queued.lock().unwrap().as_slice(), ["req-expired"]);
    h
}

#[test]
fn an_omission_in_the_device_directory_restarts_only_runs_missing_from_their_thread() {
    let h = resumed_directory();
    let reopened = h.open();
    let get = |id: &str| reopened.requirements_get(json!({"run_id":id})).unwrap();
    let present = get("req-present");
    assert_eq!(present["engine"], "brain");
    assert_eq!(present["wait"]["wait_id"], "wait-1");
    let expired = get("req-expired");

    assert!(expired["wait"].is_null());
    assert_eq!(expired["status"], "active");
}

#[test]
fn invalid_starts_leave_no_workflow_or_command_receipt() {
    let (h, repo) = Harness::new().with_git();
    let wf = h.open();
    let requests = [
        json!({"definition_id":"unregistered-flow"}),
        json!({"definition_id":"tamma-ai.issue-to-pr"}),
        json!({"definition_id":"adl.plan","repo_path":repo.join("README.md")}),
        json!({"definition_id":"adl.plan","repo_path":repo.join("absent")}),
    ];
    for mut request in requests {
        request["command_id"] = json!("reusable");
        assert!(wf.workflow_start(request, "local:test").is_err());
    }
    for key in [
        "lint_command",
        "test_command",
        "build_command",
        "preview_command",
    ] {
        wf.set_project_config(Arc::new(move |_| Ok(json!({(key):[2]}))));
        let request = json!({
            "definition_id":"adl.plan", "repo_path":repo, "command_id":"reusable", "wait":false
        });
        let res = wf.workflow_start(request, "local:test");
        assert!(res.unwrap_err().message.contains(key), "{key}");
    }
    assert_eq!(wf.workflow_list(json!({})).unwrap()["workflows"], json!([]));
    wf.set_project_config(Arc::new(|_| Ok(json!({}))));
    let run = wf
        .workflow_start(
            json!({"definition_id":"adl.plan","command_id":"reusable","wait":false}),
            "local:test",
        )
        .unwrap();
    assert!(run["workflow_id"].is_string());
    assert_ne!(run["replayed"], true);
}

#[test]
#[ignore = "BUG: requirements recovery clears the expired remote token but does not persist the local engine"]
fn the_restarted_requirements_driver_reads_the_local_engine_after_remote_expiry() {
    let h = resumed_directory();
    let saved = h
        .open()
        .requirements_get(json!({"run_id":"req-expired"}))
        .unwrap();
    assert_eq!(saved["engine"], "local");
}

#[test]
fn startup_rearms_a_devrun_backoff_and_wakes_it_at_the_deadline() {
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let due = h.clock_now() + 800;
    db.execute("INSERT INTO dev_runs(run_id,kind,workflow_id,engine,project_id,thread_id,wire_thread_id,origin,status,phase,stage,waiting_for,started_at_ms,updated_at_ms)
        VALUES ('coding-due','coding','desktop-coding','brain','shop','thread','wire','chat','active','start','design','none',0,0)",[]).unwrap();
    db.execute(
        "INSERT INTO dev_run_data(run_id, request, facts) VALUES ('coding-due','Check exports',?1)",
        [json!({"retry_after_ms":due}).to_string()],
    )
    .unwrap();
    drop(wf);
    let restarted = h.open();
    let delays = Arc::new(Mutex::new(Vec::new()));
    let seen = delays.clone();
    restarted.set_delayed_kicker(Arc::new(move |id, ms| seen.lock().unwrap().push((id, ms))));
    restarted.set_kicker(Arc::new(|_| {}));
    restarted.recover().unwrap();
    let scheduled = delays.lock().unwrap();
    assert!(scheduled.contains(&("coding-due".to_owned(), 800)));
    drop(scheduled);
    h.clock.advance(799);
    assert!(restarted.backoff_tick().unwrap().is_empty());
    h.clock.advance(1);
    assert_eq!(restarted.backoff_tick().unwrap(), ["coding-due"]);
    assert!(restarted.resume_backoff("coding-due").unwrap());
}

#[test]
fn workflow_retries_are_resumed_once_and_only_for_the_waiting_generation() {
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let due = h.clock_now() + 800;
    let mut ids = vec![];
    for stale in [false, true] {
        let run = wf
            .workflow_start(
                json!({"definition_id":"adl.plan","wait":false}),
                "local:test",
            )
            .unwrap();
        let id = run["workflow_id"].as_str().unwrap().to_owned();
        let generation = run["generation"].as_i64().unwrap() + i64::from(stale);
        let backoff = json!({"cloud_backoff":{"generation":generation,"retry_after_ms":due}});
        db.execute(
            "UPDATE workflows SET status='waiting',escalation=?2 WHERE workflow_id=?1",
            rusqlite::params![id, backoff.to_string()],
        )
        .unwrap();
        ids.push(id);
    }
    drop(wf);
    let restarted = h.open();
    restarted.set_kicker(Arc::new(|_| {}));
    assert!(restarted.backoff_tick().unwrap().is_empty());
    h.clock.advance(800);
    assert_eq!(restarted.backoff_tick().unwrap(), [ids[0].clone()]);
    assert!(restarted.backoff_tick().unwrap().is_empty());
    assert_eq!(common::status(&h.open(), &ids[0])["status"], "running");
    assert_eq!(common::status(&h.open(), &ids[1])["status"], "waiting");
}

#[test]
fn an_incomplete_lifecycle_checkpoint_reports_its_missing_input_without_accepting_the_plan() {
    for (phase, context, keep_document, reason) in [
        (
            "review",
            json!({}),
            false,
            "review phase without a document",
        ),
        (
            "accept",
            json!({}),
            false,
            "accept phase without a document",
        ),
        (
            "settle",
            json!({}),
            false,
            "settle phase without a document",
        ),
        ("settle", json!({}), true, "settle phase without a review"),
        (
            "done",
            json!({}),
            false,
            "an accepted lifecycle run has no document",
        ),
        (
            "await_decision",
            json!({}),
            true,
            "await phase without a bookmark",
        ),
        (
            "await_decision",
            json!({"bookmark_id":"removed"}),
            true,
            "bookmark removed vanished",
        ),
        ("unknown", json!({}), true, "unknown lifecycle phase"),
    ] {
        let h = Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value":40}), "local:test")
            .unwrap();
        let request = json!({
            "definition_id":"adl.plan", "project_id":"shop", "brief":"Plan an invoice export"
        });
        let run = wf.workflow_start(request, "local:test").unwrap();
        let id = run["workflow_id"].as_str().unwrap();
        assert_eq!(
            common::pending_task(&wf, id)["action_key"],
            "document-type:plan"
        );
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        assert_eq!(
            db.execute(
                "UPDATE lifecycle_runs SET phase=?1, context=?2, last_review_id=NULL,
            current_document_id=CASE WHEN ?3 THEN current_document_id ELSE NULL END
            WHERE workflow_id=?4 AND stage_id='plan'",
                rusqlite::params![phase, context.to_string(), keep_document, id]
            )
            .unwrap(),
            1
        );
        drop(wf);
        let reopened = h.open();
        assert_eq!(reopened.drive(id).unwrap(), "failed", "{phase}");
        let state = common::status(&reopened, id);
        assert!(
            state["escalation"]["message"]
                .as_str()
                .unwrap()
                .contains(reason),
            "{phase}: {}",
            state["escalation"]
        );
        assert!(state["accepted"].get("plan").is_none());
        assert_eq!(state["completion_check"]["verdict"], "not_finished");
    }
}

fn seed_debug_wait(db: &rusqlite::Connection, id: &str, work: &str, thread: &str) {
    let wait = json!({
        "wait_id":"ask-debug", "stage_id":"intake", "kind":"question", "question":"Where does it fail?",
        "options":[{"id":"answer","label":"Answer"}], "questions":[{"id":"q","text":"Which screen?"}]
    });
    db.execute(
        "INSERT INTO dev_runs(run_id,kind,workflow_id,engine,work_workflow_id,project_id,thread_id,
            wire_thread_id,origin,status,phase,stage,waiting_for,wait,started_at_ms,updated_at_ms)
         VALUES (?1,'debug','adl.debug','local',?2,'shop',?3,'wire','chat','active','human','intake','human',?4,0,0)",
        rusqlite::params![id, work, thread, wait.to_string()],
    ).unwrap();
    db.execute(
        "INSERT INTO dev_run_data(run_id,request) VALUES (?1,'Reproduce display issue')",
        [id],
    )
    .unwrap();
}

#[test]
fn a_debug_answer_replays_after_restart_and_only_unanswered_runs_still_request_input() {
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for (id, work, thread) in [
        ("debug-a", "work-a", "screen"),
        ("debug-b", "work-b", "report"),
    ] {
        seed_debug_wait(&db, id, work, thread);
    }
    wf.set_kicker(Arc::new(|_| {}));
    let base =
        json!({"run_id":"debug-a","wait_id":"ask-debug","choice":"answer","command_id":"reply-1"});
    let mut answer = base.clone();
    answer["answers"] = json!([{"question_id":"q","answer":"Invoices"}]);
    assert!(wf.devruns_respond(base, "local:test").is_err());
    wf.devruns_respond(answer.clone(), "local:test").unwrap();
    let reopened = h.open();
    reopened
        .devruns_respond(answer.clone(), "local:test")
        .unwrap();
    answer["note"] = json!("Conflicting retry");
    assert!(reopened.devruns_respond(answer, "local:test").is_err());
    for (work, thread, waiting) in [("work-a", "screen", false), ("work-b", "report", true)] {
        let list = reopened
            .devruns_list(json!({"work_workflow_id":work,"thread_id":thread}))
            .unwrap();
        let runs = list["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0]["waiting_for_you"], waiting);
    }
    let answers: String = db
        .query_row(
            "SELECT json_extract(facts,'$.answers') FROM dev_run_data WHERE run_id='debug-a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&answers).unwrap(),
        ["Q: Which screen?\nA: Invoices"]
    );
}

#[test]
fn unreadable_local_checkpoints_report_a_store_error_for_every_incoming_operation() {
    use tamma_workflows::devruns::{DevBackend, Kind, LocalBackend as DevPolicy, StepReceipt};
    let token = r#"{"stage":"interrupted""#;
    let requirements = LocalBackend::default();
    let expected = tamma_core::ErrorCode::Internal;
    for error in [
        requirements
            .next_step(token, 1, "assess", &ReqReceipt::succeeded(), 0)
            .unwrap_err(),
        requirements
            .respond(token, "wait", "answer", 0)
            .unwrap_err(),
        requirements.cancel(token).unwrap_err(),
    ] {
        assert_eq!(error.code, expected);
        assert_eq!(error.message, "the local requirements state is unreadable");
    }
    for kind in [Kind::Coding, Kind::Debug] {
        let policy = DevPolicy {
            kind,
            wait_secs: 60,
        };
        for error in [
            policy
                .next_step(
                    token,
                    1,
                    "intake",
                    &StepReceipt::with_status(tamma_workflows::devruns::receipt::Status::Succeeded),
                    0,
                )
                .unwrap_err(),
            policy
                .respond(token, "wait", "answer", None, 0)
                .unwrap_err(),
            policy.cancel(token).unwrap_err(),
        ] {
            assert_eq!(error.code, expected);
            assert_eq!(error.message, "the local run state is unreadable");
        }
    }
}

#[test]
fn legacy_reviewer_questions_resume_with_the_saved_choice_or_an_automatic_retry() {
    for choice in [None, Some("accept"), Some("reject")] {
        let h = Harness::new();
        let wf = h.open();
        wf.governance_dial_set(json!({"value":100}), "local:test")
            .unwrap();
        wf.set_kicker(Arc::new(|_| {}));
        let run = wf
            .workflow_start(
                json!({
                    "definition_id":"adl.plan", "project_id":"shop", "wait":false,
                    "brief":"Plan the invoice export"
                }),
                "local:test",
            )
            .unwrap();
        let id = run["workflow_id"].as_str().unwrap();
        let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
        let closed_at = choice.map(|_| "2026-10-01T00:00:01Z");
        let response = choice.map(|c| json!({"decision":c,"by":"local:test"}).to_string());
        db.execute(
            "INSERT INTO bookmarks(bookmark_id,workflow_id,generation,gate,subject_id,subject_revision,
                attempt,request,response_schema,opened_at,closed_at,consumed_by,response)
             VALUES ('old-reviewer',?1,1,'reviewer','plan','1',0,'{}','escalation-decision/v1',
                '2026-10-01T00:00:00Z',?2,?3,?4)",
            rusqlite::params![id,closed_at,choice.map(|_| "local:test"),response]
        ).unwrap();
        db.execute(
            "INSERT INTO tasks(task_id,bookmark_id,kind,workflow_id,issue_id,project_id,title,summary,
                subject,action_key,reason,severity,revision,state,response,created_at,updated_at)
             VALUES ('review-task','old-reviewer','reviewer',?1,'','shop','Who should review?',
                'Choose a reviewer','{}','document-type:review','no reviewer','info',1,?2,?3,
                '2026-10-01T00:00:00Z','2026-10-01T00:00:00Z')",
            rusqlite::params![id,if choice.is_some() {"resolved"} else {"pending"},response]
        ).unwrap();
        db.execute(
            "UPDATE workflows SET status='waiting',
            escalation=json_object('reviewer_bookmark','old-reviewer') WHERE workflow_id=?1",
            [id],
        )
        .unwrap();
        drop(wf);
        let reopened = h.open();
        let outcome = reopened.drive(id).unwrap();
        let cards = reopened
            .task_inbox(json!({"workflow_id":id,"state":"resolved"}))
            .unwrap();
        let legacy = cards["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["task_id"] == "review-task")
            .unwrap();
        assert_eq!(legacy["response"]["decision"], choice.unwrap_or("retry"));
        match choice {
            None => {
                assert_eq!(legacy["revision"], 2);
                assert_eq!(legacy["resolved_by"], "local");
                assert!(common::status(&reopened, id)["accepted"]["plan"].is_string());
            }
            Some("accept") => {
                assert_eq!(outcome, "waiting");
                let next = common::pending_task(&reopened, id);
                assert!(
                    next["summary"]
                        .as_str()
                        .unwrap()
                        .contains("you are the reviewer"),
                    "{next}"
                );
            }
            _ => {
                assert_eq!(outcome, "cancelled");
                assert!(common::status(&reopened, id)["accepted"]
                    .get("plan")
                    .is_none());
            }
        }
    }
}

#[test]
#[ignore = "BUG: requirements.list limits the project before filtering by thread and hides an open question"]
fn the_requirements_thread_lists_its_run_even_when_another_thread_has_a_newer_run() {
    let h = Harness::new();
    let wf = h.open();
    seed_wait(&h, "req-a", "invoices");
    seed_wait(&h, "req-b", "billing");
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    db.execute(
        "UPDATE requirements_runs SET updated_at_ms=10 WHERE run_id='req-b'",
        [],
    )
    .unwrap();
    let page = wf
        .requirements_list(json!({"project_id":"shop","thread_id":"invoices","limit":1}))
        .unwrap();
    assert_eq!(page["runs"][0]["run_id"], "req-a", "{page}");
}

#[test]
#[ignore = "BUG: devruns.list applies its page limit before its thread and parent workflow filters"]
fn a_workflow_lists_its_own_debug_run_when_the_latest_run_belongs_to_another_workflow() {
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    seed_debug_wait(&db, "debug-a", "work-a", "invoices");
    seed_debug_wait(&db, "debug-b", "work-b", "billing");
    db.execute(
        "UPDATE dev_runs SET updated_at_ms=10 WHERE run_id='debug-b'",
        [],
    )
    .unwrap();
    for filter in [
        json!({"thread_id":"invoices","limit":1}),
        json!({"work_workflow_id":"work-a","limit":1}),
    ] {
        let page = wf.devruns_list(filter).unwrap();
        assert_eq!(page["runs"][0]["run_id"], "debug-a", "{page}");
    }
}

#[test]
fn routing_a_held_message_consumes_only_that_message_and_persists_its_text_in_the_answer() {
    let h = Harness::new();
    let wf = h.open();
    seed_wait(&h, "req-a", "invoices");
    wf.set_kicker(Arc::new(|_| {}));
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    let held = json!([{"message_id":"scope","text":"For billing admins only"},{"message_id":"next","text":"Add a separate report"}]);
    db.execute(
        "UPDATE requirements_data SET held_message=?1 WHERE run_id='req-a'",
        [held.to_string()],
    )
    .unwrap();
    for (message, route) in [("removed", "answer"), ("scope", "unknown")] {
        assert!(wf
            .requirements_route(
                json!({"run_id":"req-a","message_id":message,"route":route}),
                "local:test"
            )
            .is_err());
        let state = wf.requirements_get(json!({"run_id":"req-a"})).unwrap();
        assert_eq!(state["held_messages"], held);
        assert_eq!(state["answers"], json!([]));
    }
    wf.requirements_route(
        json!({"run_id":"req-a","message_id":"scope","route":"answer"}),
        "local:test",
    )
    .unwrap();
    let state = h
        .open()
        .requirements_get(json!({"run_id":"req-a"}))
        .unwrap();
    assert_eq!(state["held_messages"], json!([held[1]]));
    assert_eq!(state["answers"][0]["note"], "For billing admins only");
}

#[test]
#[ignore = "BUG: replaying requirements.respond returns a receipt without the run status and phase"]
fn replaying_a_requirements_answer_returns_the_run_state_shown_for_the_first_answer() {
    let h = Harness::new();
    let wf = h.open();
    seed_wait(&h, "req-one", "invoices");
    wf.set_kicker(Arc::new(|_| {}));
    let answer = json!({"run_id":"req-one","wait_id":"wait-1","choice":"answer","note":"Admins only","command_id":"reply-1"});
    let first = wf
        .requirements_respond(answer.clone(), "local:test")
        .unwrap();
    let replay = h.open().requirements_respond(answer, "local:test").unwrap();
    assert_eq!(first["phase"], "respond");
    for field in ["run_id", "status", "phase", "waiting_for_you"] {
        assert_eq!(replay[field], first[field], "{field}: {replay}");
    }
}

#[test]
#[ignore = "BUG: replaying devruns.respond returns a receipt without the run status and phase"]
fn replaying_a_debug_answer_returns_the_run_state_shown_for_the_first_answer() {
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    seed_debug_wait(&db, "debug-a", "work-a", "invoices");
    wf.set_kicker(Arc::new(|_| {}));
    let answer = json!({"run_id":"debug-a","wait_id":"ask-debug","choice":"answer","note":"Invoices","command_id":"reply-1"});
    let first = wf.devruns_respond(answer.clone(), "local:test").unwrap();
    let replay = h.open().devruns_respond(answer, "local:test").unwrap();
    assert_eq!(first["phase"], "respond");
    for field in ["run_id", "status", "phase", "waiting_for_you"] {
        assert_eq!(replay[field], first[field], "{field}: {replay}");
    }
}

#[test]
fn cancelling_a_coding_run_retires_its_open_debug_child_and_keeps_finished_siblings() {
    let h = Harness::new();
    let wf = h.open();
    let db = rusqlite::Connection::open(h.config().dir.join("workflows.sqlite")).unwrap();
    for id in [
        "coding-parent",
        "debug-active",
        "debug-complete",
        "debug-independent",
    ] {
        seed_debug_wait(&db, id, "owner", "invoice");
    }
    db.execute("UPDATE dev_runs SET kind='coding',workflow_id='adl.coding',work_workflow_id=NULL WHERE run_id='coding-parent'",[]).unwrap();
    db.execute("UPDATE dev_runs SET parent_run_id='coding-parent',work_workflow_id=NULL WHERE run_id IN ('debug-active','debug-complete')",[]).unwrap();
    db.execute("UPDATE dev_runs SET status='completed',phase='done',wait=NULL,waiting_for='none',outcome_code='fixed' WHERE run_id='debug-complete'",[]).unwrap();
    let request = json!({"run_id":"coding-parent", "reason":"Changed scope"});
    let first = wf.devruns_cancel(request.clone(), "local:test").unwrap();
    let reopened = h.open();
    assert_eq!(
        reopened.devruns_cancel(request, "local:test").unwrap(),
        first
    );
    for id in ["coding-parent", "debug-active"] {
        let run = reopened.devruns_get(json!({"run_id":id})).unwrap();
        assert_eq!(run["status"], "cancelled");
        assert_eq!(run["waiting_for_you"], false);
        assert_eq!(run["phase"], "done");
    }
    let sibling = reopened
        .devruns_get(json!({"run_id":"debug-complete"}))
        .unwrap();
    assert_eq!(sibling["status"], "completed");
    let active = reopened.devruns_list(json!({"project_id":"shop"})).unwrap();
    assert_eq!(active["runs"].as_array().unwrap().len(), 1);
    assert_eq!(active["runs"][0]["run_id"], "debug-independent");
    assert_eq!(active["runs"][0]["waiting_for_you"], true);
}
